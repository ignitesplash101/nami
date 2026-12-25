"""Ask CI whether this commit passed, so that the deployment does not repeat its work.

- It passed: write the passed file. The test steps then skip what CI already ran.
  The file names the image that CI published, for the build step. Without a name,
  that step builds the image.
- It finished without passing: fail, which stops the deployment.
- No answer: write nothing. The tests and the image build then run here.
"""

import argparse
import json
import re
import sys
import time
from http.client import HTTPException
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen

API = "https://api.github.com"
WAIT_SECONDS = 15 * 60
# CI never passes sooner than this. An address may send only 60 requests an
# hour, and build machines can share one, so do not ask in vain.
FIRST_PAUSE_SECONDS = 120
PAUSE_SECONDS = 20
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
NO_ANSWER = (OSError, HTTPException, ValueError, KeyError, TypeError)


def ask(path):
    with urlopen(API + path, timeout=25) as response:
        return json.load(response)


def finished_run(repo, commit):
    runs = ask(f"/repos/{repo}/actions/workflows/ci.yml/runs?head_sha={commit}&event=push")["workflow_runs"]
    if runs and runs[0]["head_sha"] == commit and runs[0]["status"] == "completed":
        return runs[0]
    return None


def missing_checks(jobs):
    passed = {step["name"] for job in jobs for step in job["steps"] if step["conclusion"] == "success"}
    return [name for name in CHECKS if name not in passed]


def published_image(repo, jobs):
    """Return the image that this CI run published, or "" if there is none.

    The digest comes from the run itself. A tag in the registry could be moved.
    """
    image = re.compile(rf"ghcr\.io/{re.escape(repo)}@sha256:[0-9a-f]{{64}}")
    try:
        for job in jobs:
            if job["name"] == "production image" and job["conclusion"] == "success":
                for note in ask(f"/repos/{repo}/check-runs/{job['id']}/annotations"):
                    if note["title"] == "image" and image.fullmatch(note["message"]):
                        return note["message"]
        print("CI published no image.", flush=True)
    except NO_ANSWER as error:
        print(f"CI's image is unavailable: {error!r}", flush=True)
    return ""


def wait_for_ci(repo, commit):
    """Return CI's image ("" for none), or None if CI cannot vouch for the commit. Exit if it did not pass."""
    deadline = time.monotonic() + WAIT_SECONDS
    pause = FIRST_PAUSE_SECONDS
    while True:
        try:
            run = finished_run(repo, commit)
            if run:
                if run["conclusion"] != "success":
                    sys.exit(f"Not deployed: CI ended with {run['conclusion']}. See {run['html_url']}")
                # "all" includes the jobs that a partial re-run did not repeat.
                jobs = ask(f"/repos/{repo}/actions/runs/{run['id']}/jobs?filter=all&per_page=100")["jobs"]
                missing = missing_checks(jobs)
                print(f"CI passed: {run['html_url']}", flush=True)
                if missing:
                    print(f"But it did not run: {', '.join(missing)}", flush=True)
                    return None
                return published_image(repo, jobs)
            print("CI has not finished.", flush=True)
        except NO_ANSWER as error:
            print(f"CI's result is unavailable: {error!r}", flush=True)
            # Over the limit or not found. Asking again would not help.
            if isinstance(error, HTTPError) and error.code < 500:
                return None
        if time.monotonic() + pause > deadline:
            return None
        time.sleep(pause)
        pause = PAUSE_SECONDS


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--trigger", required=True, help="empty in a manual build")
    parser.add_argument("--passed-file", type=Path, required=True)
    args = parser.parse_args(argv)
    # A manual build uploads files, which may differ from the commit.
    image = wait_for_ci(args.repo, args.commit) if args.trigger and args.commit else None
    if image is None:
        print("The tests and the image build run here.")
    else:
        args.passed_file.write_text(image, encoding="utf-8")
        print(f"The test steps skip what CI already ran. Image: {image or 'built here'}")


if __name__ == "__main__":
    main()
