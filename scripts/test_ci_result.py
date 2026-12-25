"""Tests for ci_result.py and for the deploy gate that relies on it.

Run with: python3 -m unittest discover -s scripts
"""

import contextlib
import io
import json
import re
import subprocess
import tempfile
import textwrap
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock

import ci_result

ROOT = Path(__file__).resolve().parent.parent
CLOUDBUILD = (ROOT / "cloudbuild.yaml").read_text(encoding="utf-8")
CI = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
DOCKERFILE = (ROOT / "Dockerfile").read_text(encoding="utf-8")
COMMIT = "a" * 40
IMAGE = "ghcr.io/owner/name@sha256:" + "1" * 64

# The CI step that covers each command that the deployment can skip.
DEPLOYMENT_COMMANDS = {
    "Rustfmt check": "cargo fmt --all -- --check",
    "Clippy lint and build": "cargo build --workspace --all-targets --locked",
    "Cargo test": "cargo test --workspace --locked",
    "Production dependency audit": "npm audit --omit=dev --audit-level=high",
    "MCP widget build parity": "npm run check:widget",
    "ESLint": "npm run lint",
    "TypeScript type check": "npm run typecheck",
    "Vitest": "npm test",
    "Bundle budget unit tests": "npm run test:budget",
    "Production build": "npx vite build",
    "Enforce bundle budgets": "npm run bundle:check",
}
# The deployment has a cheaper form of one command, and leaves these tests to CI.
CI_COMMANDS = DEPLOYMENT_COMMANDS | {
    "Production build": "npm run build",
    "Deploy gate tests": "python3 -m unittest discover -s scripts",
}


class Clock:
    """Replaces the time module, so that waiting takes no time."""

    now = 0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


def ci_run(conclusion="success", status="completed", commit=COMMIT):
    return {"id": 7, "head_sha": commit, "status": status, "conclusion": conclusion,
            "html_url": "https://ci.example/runs/7"}


@contextlib.contextmanager
def ci_service(*answers, jobs_status=200, skipped=(), ends_after=0, image=IMAGE, image_job="success", notes_status=200):
    """Give each request for runs the next answer, then repeat the last one.

    An answer is a run, None for no run yet, an HTTP error status, or raw text.
    Before ends_after seconds have passed, the run is in progress.
    """
    answers, asked = list(answers), []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            asked.append(self.path)
            if "/jobs" in self.path:
                status, body = jobs_status, {"jobs": [
                    {"id": 8, "name": "all tests", "conclusion": "success", "steps": [
                        {"name": name, "conclusion": "skipped" if name in skipped else "success"}
                        for name in CI_COMMANDS]},
                    {"id": 9, "name": "production image", "conclusion": image_job, "steps": []}]}
            elif self.path.endswith("/check-runs/9/annotations"):
                status, body = notes_status, [{"title": "", "message": "Something else"},
                                              {"title": "image", "message": image}]
            else:
                answer = answers.pop(0) if len(answers) > 1 else answers[0]
                if ci_result.time.now < ends_after:
                    answer = ci_run(None, "in_progress")
                status = answer if isinstance(answer, int) else 200
                body = answer if isinstance(answer, str) else {"workflow_runs": [answer] if answer else []}
            data = (body if isinstance(body, str) else json.dumps(body)).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
    try:
        with mock.patch.multiple(ci_result, API=f"http://127.0.0.1:{server.server_port}", time=Clock()):
            yield asked
    finally:
        server.shutdown()
        server.server_close()


def run_step(commit=COMMIT, trigger="on-push"):
    """Return the passed file's text (None if there is no file), and why the deployment stopped (None if it did not)."""
    with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()):
        passed_file = Path(folder, "passed")
        stopped = None
        try:
            ci_result.main(["--repo=owner/name", f"--commit={commit}", f"--trigger={trigger}",
                            f"--passed-file={passed_file}"])
        except SystemExit as stop:
            stopped = str(stop.code)
        return passed_file.read_text() if passed_file.exists() else None, stopped


class CiResultTest(unittest.TestCase):
    def test_passed_ci_skips_the_tests(self):
        with ci_service(ci_run()) as asked:
            self.assertEqual(run_step(), (IMAGE, None))
        self.assertIn(f"/repos/owner/name/actions/workflows/ci.yml/runs?head_sha={COMMIT}", asked[0])
        self.assertIn("event=push", asked[0])

    def test_builds_the_image_here_when_ci_published_none(self):
        for problem in ({"image_job": "failure"}, {"image_job": None}, {"notes_status": 403}, {"notes_status": 503},
                        {"image": "ghcr.io/owner/name:latest"}, {"image": IMAGE.replace("owner", "other")},
                        {"image": IMAGE + " --help"}, {"image": ""}):
            with self.subTest(problem), ci_service(ci_run(), **problem):
                self.assertEqual(run_step(), ("", None))

    def test_finishing_without_passing_stops_the_deployment(self):
        # Cancelled: a newer push did it, and that commit's deployment includes this one.
        for conclusion in ("failure", "cancelled", "timed_out", "startup_failure", None):
            with self.subTest(conclusion), ci_service(ci_run(conclusion)):
                passed, stopped = run_step()
                self.assertIsNone(passed)
                self.assertIn("https://ci.example/runs/7", stopped or "")

    def test_waits_for_a_run_that_has_not_started_or_finished(self):
        with ci_service(None, ci_run(None, "queued"), ci_run(None, "in_progress"), ci_run()):
            self.assertEqual(run_step(), (IMAGE, None))

    def test_a_passing_problem_does_not_end_the_wait(self):
        for problem in (502, "not JSON", "{}"):
            with self.subTest(problem), ci_service(problem, ci_run()):
                self.assertEqual(run_step(), (IMAGE, None))

    def test_runs_the_tests_here_without_an_answer_in_time(self):
        for answer in (None, ci_run(None, "in_progress"), 503, "not JSON", "{}"):
            with self.subTest(answer), ci_service(answer) as asked:
                self.assertEqual(run_step(), (None, None))
                # Below the 60 requests that an address may send in an hour.
                self.assertIn(len(asked), range(2, 45))

    def test_sees_the_result_soon_after_ci_ends(self):
        for ends_after in (30, 200, 300, 600):
            with self.subTest(ends_after), ci_service(ci_run(), ends_after=ends_after) as asked:
                self.assertEqual(run_step(), (IMAGE, None))
                self.assertLessEqual(ci_result.time.now - max(ends_after, 120), 20)
                self.assertLess(len(asked), 30)

    def test_runs_the_tests_here_when_ci_cannot_be_reached(self):
        with ci_service(None):
            closed = ci_result.API
        with mock.patch.multiple(ci_result, API=closed, time=Clock()):
            self.assertEqual(run_step(), (None, None))

    def test_a_refusal_ends_the_wait_at_once(self):
        for status in (403, 404, 429):
            with self.subTest(status), ci_service(status) as asked:
                self.assertEqual(run_step(), (None, None))
                self.assertEqual(len(asked), 1)

    def test_runs_the_tests_here_when_ci_left_a_check_out(self):
        for name in CI_COMMANDS:
            with self.subTest(name), ci_service(ci_run(), skipped=[name]):
                self.assertEqual(run_step(), (None, None))

    def test_runs_the_tests_here_when_the_checks_cannot_be_read(self):
        for status in (403, 503):
            with self.subTest(status), ci_service(ci_run(), jobs_status=status):
                self.assertEqual(run_step(), (None, None))

    def test_a_result_for_another_commit_does_not_count(self):
        with ci_service(ci_run(commit="b" * 40)):
            self.assertEqual(run_step(), (None, None))

    def test_a_manual_build_never_asks(self):
        # It uploads files, which may differ from the commit.
        for build in ({"trigger": ""}, {"commit": ""}):
            with self.subTest(build), ci_service(ci_run()) as asked:
                self.assertEqual(run_step(**build), (None, None))
                self.assertEqual(asked, [])


class DeployGateTest(unittest.TestCase):
    def setUp(self):
        self.steps = {block.split("\n", 1)[0]: block for block in CLOUDBUILD.split("\n  - id: ")[1:]}

    def test_ci_runs_every_check_that_the_deployment_can_skip(self):
        script = "".join(re.search(r"\n      - \|\n((?: {8}.*\n)+)", self.steps[step])[1]
                         for step in ("backend-tests", "frontend-tests"))
        setup = ("#", "set -e", "if ", "cd ", "rustup ", "export ", "npm ci ")
        commands = [line.strip() for line in script.splitlines() if not line.strip().startswith(setup)]
        self.assertEqual(sorted(commands), sorted(DEPLOYMENT_COMMANDS.values()))
        self.assertEqual(set(ci_result.CHECKS), set(CI_COMMANDS))
        ci_steps = dict(re.findall(r"- name: (.+)\n(?:(?!\s+- ).*\n)*?\s+run: (.+)", CI))
        self.assertEqual({name: ci_steps.get(name) for name in CI_COMMANDS}, CI_COMMANDS)

    def test_the_build_is_also_the_lint_gate(self):
        for settings in (self.steps["backend-tests"].replace("=", ": "), CI):
            self.assertRegex(settings, r"RUSTC_WORKSPACE_WRAPPER: clippy-driver\b")
            self.assertRegex(settings, r"RUSTFLAGS: -Dwarnings\b")

    def test_nothing_is_published_before_every_gate(self):
        waits = {step: set(re.findall(r"[\w-]+", re.search(r"\n    waitFor: \[(.*)\]", block)[1]))
                 for step, block in self.steps.items()}
        self.assertEqual(waits["push"], {"build", "ci-result", "backend-tests", "frontend-tests"})
        for step in ("build", "backend-tests", "frontend-tests"):
            self.assertEqual(waits[step], {"ci-result"})
        for step in ("deploy", "deploy-curator-job"):
            self.assertEqual(waits[step], {"push"})

    def test_the_test_steps_look_for_the_file_that_ci_result_writes(self):
        self.assertIn("--passed-file=/gate/passed\n", self.steps["ci-result"])
        for step in ("backend-tests", "frontend-tests"):
            self.assertIn("if [ -e /gate/passed ]; then", self.steps[step])
        for step in ("ci-result", "build", "backend-tests", "frontend-tests"):
            self.assertIn("path: /gate\n", self.steps[step])

    def build_step(self, passed, pull_works=True):
        """Run the build step's own script with a stand-in for docker. Return the docker commands."""
        values = {"_REGION": "region", "PROJECT_ID": "project", "_AR_REPO": "apps", "_SERVICE": "nami",
                  "SHORT_SHA": COMMIT[:7]}
        script = textwrap.dedent(re.search(r"\n      - \|\n((?: {8}.*\n|\n)+)", self.steps["build"])[1])
        script = re.sub(r"\$\{(\w+)\}", lambda name: values[name[1]], script).replace("$$", "$")
        with tempfile.TemporaryDirectory() as folder:
            log, docker = Path(folder, "log"), Path(folder, "docker")
            docker.write_text(f'#!/bin/sh\necho "$@" >> {log}\n[ "$1" != pull ] || {str(pull_works).lower()}\n')
            docker.chmod(0o755)
            if passed is not None:
                Path(folder, "passed").write_text(passed)
            subprocess.run(["sh", "-c", script.replace("/gate/", f"{folder}/")], check=True,
                           env={"PATH": f"{folder}:/usr/bin:/bin"})
            return log.read_text().splitlines()

    def test_the_build_step_uses_the_image_from_ci(self):
        ours = "region-docker.pkg.dev/project/apps/nami"
        pull, build, latest = f"pull {IMAGE}", f"build -t {ours}:aaaaaaa .", f"tag {ours}:aaaaaaa {ours}:latest"
        self.assertEqual(self.build_step(IMAGE), [pull, f"tag {IMAGE} {ours}:aaaaaaa", latest])
        self.assertEqual(self.build_step(IMAGE, pull_works=False), [pull, build, latest])
        for passed in ("", None):
            self.assertEqual(self.build_step(passed), [build, latest])

    def test_only_the_image_job_may_fail_and_publish(self):
        jobs = {block.split(":", 1)[0]: block for block in re.split(r"\n  (?=[\w-]+:\n    )", CI)[1:]}
        image = jobs.pop("image")
        self.assertIn("\n    if: github.event_name == 'push'\n", image)
        self.assertIn("\n    name: production image\n", image)
        self.assertIn("\n      IMAGE: ghcr.io/${{ github.repository }}:${{ github.sha }}\n", image)
        self.assertIn("::notice title=image::", image)
        self.assertIn(f" AS {re.search('--target ([a-z-]+) ', image)[1]}\n", DOCKERFILE)
        self.assertIn("\n    continue-on-error: true\n", image)
        self.assertIn("\n      packages: write\n", image)
        # A step that is allowed to fail would still count as passed.
        rest = CI.split("\njobs:\n")[0] + "".join(jobs.values())
        self.assertNotIn("continue-on-error", rest)
        self.assertNotIn(": write", rest)

    def test_a_refused_image_is_sent_again(self):
        script = textwrap.dedent(re.search(r"\n      - name: Publish\n(?:.*\n)+?        run: \|\n((?: {10}.*\n)+)", CI)[1])
        for refusals, published in ((0, True), (1, True), (9, False)):
            with self.subTest(refusals), tempfile.TemporaryDirectory() as folder:
                log, docker = Path(folder, "log"), Path(folder, "docker")
                docker.write_text(f'#!/bin/sh\necho "$@" >> {log}\n[ "$1" != inspect ] || echo {IMAGE}\n'
                                  f'[ "$1" != push ] || [ "$(grep -c ^push {log})" -gt {refusals} ]\n')
                docker.chmod(0o755)
                Path(folder, "sleep").symlink_to("/bin/true")
                step = subprocess.run(["bash", "-e", "-c", script], capture_output=True, text=True,
                                      env={"PATH": f"{folder}:/usr/bin:/bin", "IMAGE": "name:tag"})
                self.assertEqual(step.returncode == 0, published)
                self.assertEqual(f"::notice title=image::{IMAGE}\n" in step.stdout, published)

    def browser_setup(self, slow=None):
        """Run the browser setup with stand-ins for its commands. The first attempt at `slow` takes too long.

        Return the commands with their time limits, and the package mirrors that are left.
        """
        script = re.search(r"\n      - name: Install browser runtime\n(?: {8}.*\n)*? {8}run: (?:\|\n)?((?:.*\n)+?)(?=\n)", CI)[1]
        with tempfile.TemporaryDirectory() as folder:
            log, mirrors = Path(folder, "log"), Path(folder, "apt-mirrors.txt")
            log.touch()
            mirrors.write_text("http://near/\tpriority:1\nhttps://far/\tpriority:2\n")
            commands = {
                "sudo": 'exec "$@"',
                "timeout": 'shift 2; LIMIT="$1s "; export LIMIT; shift; exec /usr/bin/timeout 1 "$@"',
                "npx": f'! grep -qsx \'APT::Get::Download-Only "true";\' "$APT_CONFIG" || only="fetch only "; echo "$LIMIT$only$*" >> {log}\n'
                       f'[ -z "$LIMIT" ] || [ "$2" != "{slow}" ] || exec sleep 5',
            }
            for name, body in commands.items():
                Path(folder, name).write_text(f"#!/bin/sh\n{body}\n")
                Path(folder, name).chmod(0o755)
            script = textwrap.dedent(script).replace("/etc/apt/", f"{folder}/")
            subprocess.run(["bash", "-e", "-c", script], check=True,
                           env={"PATH": f"{folder}:/usr/bin:/bin", "RUNNER_TEMP": folder})
            return log.read_text().splitlines(), re.findall(r"//(\w+)/", mirrors.read_text())

    def test_a_slow_download_for_the_browser_tests_is_tried_again(self):
        browsers = "chromium firefox webkit"
        fetch, packages = (f"{how}playwright install-deps {browsers}" for how in ("60s fetch only ", ""))
        limited, unlimited = (f"{how}playwright install {browsers}" for how in ("90s ", ""))
        self.assertEqual(self.browser_setup(), ([fetch, packages, limited], ["near", "far"]))
        self.assertEqual(self.browser_setup("install-deps"), ([fetch, packages, limited], ["far"]))
        self.assertEqual(self.browser_setup("install"), ([fetch, packages, limited, unlimited], ["near", "far"]))

    def test_the_browser_jobs_together_run_the_whole_suite(self):
        parts = re.search(r"\n        part: \[(.+)\]\n", CI)[1].split(", ")
        self.assertEqual(parts, [str(number) for number in range(1, len(parts) + 1)])
        self.assertIn("run: npm run e2e -- --shard=${{ matrix.part }}/${{ strategy.job-total }}\n", CI)

    def test_images_are_fetched_early_for_every_later_step(self):
        fetched = set(re.search(r"for image in (.+); do", self.steps["fetch-images"])[1].split())
        names = {step: re.search(r"\n    name: (\S+)", block)[1] for step, block in self.steps.items()}
        first = {name for step, name in names.items() if step in ("ci-result", "fetch-images")}
        self.assertEqual(fetched, set(names.values()) - first)


if __name__ == "__main__":
    unittest.main()
