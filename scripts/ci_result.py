"""Ask CI whether this commit passed, so that the deployment does not repeat its tests.

- It passed: write the passed file. The test steps then skip what CI already ran.
- It finished without passing: fail, which stops the deployment.
- No answer: write nothing. The test steps then run the tests themselves.
"""

import argparse
import json
import sys
import time
from http.client import HTTPException
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen

API = "https://api.github.com"
# CI needs 3 to 10 minutes, and the image is built in the meantime.
WAIT_SECONDS = 15 * 60
# An address may send only 60 requests an hour, and build machines can share one.
PAUSE_SECONDS = 60
# The CI steps that must have passed. test_ci_result.py, itself the last one,
# checks that they run everything that the deployment skips.
CHECKS = (
    "Rustfmt check",
    "Clippy lint and build",
    "Cargo test",
    "Production dependency audit",
    "MCP widget build parity",
    "ESLint",
    "TypeScript type check",
    "Vitest",
    "Bundle budget unit tests",
    "Production build",
    "Enforce bundle budgets",
    "Deploy gate tests",
)


def ask(path):
    with urlopen(API + path, timeout=25) as response:
        return json.load(response)


def finished_run(repo, commit):
    runs = ask(f"/repos/{repo}/actions/workflows/ci.yml/runs?head_sha={commit}&event=push")["workflow_runs"]
    if runs and runs[0]["head_sha"] == commit and runs[0]["status"] == "completed":
        return runs[0]
    return None


def missing_checks(repo, run):
    # "all" includes the jobs that a partial re-run did not repeat.
    jobs = ask(f"/repos/{repo}/actions/runs/{run['id']}/jobs?filter=all&per_page=100")["jobs"]
    passed = {step["name"] for job in jobs for step in job["steps"] if step["conclusion"] == "success"}
    return [name for name in CHECKS if name not in passed]


def ci_passed(repo, commit):
    """Wait for CI. Return False if it cannot vouch for the commit, and exit if it did not pass."""
    deadline = time.monotonic() + WAIT_SECONDS
    while True:
        try:
            run = finished_run(repo, commit)
            if run:
                if run["conclusion"] != "success":
                    sys.exit(f"Not deployed: CI ended with {run['conclusion']}. See {run['html_url']}")
                missing = missing_checks(repo, run)
                print(f"CI passed: {run['html_url']}", flush=True)
                if missing:
                    print(f"But it did not run: {', '.join(missing)}", flush=True)
                return not missing
            print("CI has not finished.", flush=True)
        except (OSError, HTTPException, ValueError, KeyError) as error:
            print(f"CI's result is unavailable: {error!r}", flush=True)
            # Over the limit or not found. Asking again would not help.
            if isinstance(error, HTTPError) and error.code < 500:
                return False
        if time.monotonic() + PAUSE_SECONDS > deadline:
            return False
        time.sleep(PAUSE_SECONDS)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--trigger", required=True, help="empty in a manual build")
    parser.add_argument("--passed-file", type=Path, required=True)
    args = parser.parse_args(argv)
    # A manual build uploads files, which may differ from the commit.
    if args.trigger and args.commit and ci_passed(args.repo, args.commit):
        args.passed_file.touch()
        print("The test steps skip what CI already ran.")
    else:
        print("The test steps run the tests here.")


if __name__ == "__main__":
    main()
