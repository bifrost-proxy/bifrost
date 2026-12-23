"""Resume a pinned Release run without rerunning Prepare or creating another tag."""

from datetime import datetime, timezone
import json
import os
import re
import subprocess
import time

BACKOFF = (300, 900, 1800)
PUBLISH = {"Create Release", "Publish npm Packages", "Update Homebrew Formula"}
PIN = re.compile(r"Frontends \((v\d+\.\d+\.\d+[-+.a-zA-Z0-9]*) @ ([a-f0-9]{40})\)")
INFRA = re.compile(
    r"job was not acquired by Runner of type hosted|hosted runner lost communication|"
    r"runner has lost communication with the server|"
    r"(?:HTTP|status code|server returned)[ :/0-9.]*\b(?:502|503|504)\b|"
    r"connect ETIMEDOUT|connection timed out|ECONNRESET",
    re.IGNORECASE,
)


def api(path, method="GET"):
    response = subprocess.check_output([
        "gh", "api", "--method", method, f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}",
    ])
    return json.loads(response) if response.strip() else {}


def transient(job):
    if not (job["name"].startswith("Build (") or PIN.fullmatch(job["name"])):
        return False
    annotations = api(f"check-runs/{job['id']}/annotations?per_page=100")
    return any(a["annotation_level"] == "failure" and INFRA.search(a["message"])
               for a in annotations)


def plan(run, jobs, mode, tag, attempt):
    if run["path"] != ".github/workflows/release.yml" or run["status"] != "completed":
        raise ValueError("Expected a completed Release run")
    if run["event"] not in ("push", "workflow_dispatch"):
        raise ValueError("Unexpected Release event")
    if run["event"] == "workflow_dispatch" and run["head_branch"] != "main":
        raise ValueError("Only releases dispatched from main can be resumed")
    if run["conclusion"] not in ("failure", "cancelled"):
        raise ValueError("No failed release to recover")
    if mode == "auto" and (run["conclusion"] != "failure" or
                           run["run_attempt"] != attempt or not 1 <= attempt <= len(BACKOFF)):
        return None
    pins = [pin for j in jobs if (pin := PIN.fullmatch(j["name"]))]
    if len(pins) != 1 or not any(j["name"] == "Prepare Release" and
                                 j["conclusion"] == "success" for j in jobs):
        if mode == "auto":
            return None
        raise ValueError("No successful, pinned release preparation")
    original, sha = pins[0].groups()
    if mode != "auto" and tag != original:
        raise ValueError("Tag does not match this Release run")
    failed = [j for j in jobs if j["conclusion"] not in ("success", "skipped")]
    if not failed:
        raise ValueError("No failed jobs")
    if mode == "publish-only" and not all(j["name"] in PUBLISH for j in failed):
        raise ValueError("Build is incomplete, use resume")
    if mode == "auto" and not all(transient(j) for j in failed):
        return None
    return original, sha, failed


def recover(run_id, mode, tag, attempt):
    if not run_id.isdecimal() or mode not in ("auto", "resume", "publish-only"):
        raise ValueError("Invalid recovery request")
    path = f"actions/runs/{run_id}"
    run = api(path)
    jobs = api(f"{path}/jobs?filter=latest&per_page=100")["jobs"]
    recovery = plan(run, jobs, mode, tag, attempt)
    if not recovery:
        print("No automatic retry: stale attempt, retry limit or non-infrastructure failure")
        return
    original, sha, failed = recovery
    if mode == "auto":
        # Other, slower matrix jobs may have already consumed the entire delay.
        finished = max(datetime.fromisoformat(j["completed_at"].replace("Z", "+00:00"))
                       for j in failed)
        elapsed = (datetime.now(timezone.utc) - finished).total_seconds()
        time.sleep(max(0, BACKOFF[attempt - 1] - elapsed))

    latest = api("actions/workflows/release.yml/runs?per_page=1")["workflow_runs"][0]
    if (latest["id"], latest["run_attempt"], latest["status"]) != (
            int(run_id), run["run_attempt"], "completed"):
        raise ValueError("Release superseded or already retried")
    if api(f"commits/refs/tags/{original}")["sha"] != sha:
        raise ValueError("Tag has moved")
    print(f"Recovering {original} in {run['html_url']}: {[j['name'] for j in failed]}")
    if len(failed) == 1:
        api(f"actions/jobs/{failed[0]['id']}/rerun", "POST")
    else:
        api(f"{path}/rerun-failed-jobs", "POST")


if __name__ == "__main__":
    recover(os.environ["RUN_ID"], os.environ["MODE"], os.environ["TAG"],
            int(os.environ["ATTEMPT"] or 0))
