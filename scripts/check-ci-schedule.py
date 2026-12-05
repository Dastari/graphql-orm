#!/usr/bin/env python3
"""Require CI's weekly scheduled run to execute only the fresh-consumers job.

Every other job in ci.yml must carry a job-level condition that is false for the
`schedule` event, so adding a job never silently adds it to the weekly run.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCHEDULED_JOB = "fresh-consumers"
EXCLUDES_SCHEDULE = {
    "github.event_name != 'schedule'",
    "github.event_name == 'pull_request'",
    "github.event_name == 'push' && github.ref == 'refs/heads/main'",
}


def fail(message):
    sys.exit(f"ci-schedule: {message}")


def main():
    workflow = (ROOT / ".github/workflows/ci.yml").read_text()
    triggers, separator, body = workflow.partition("\njobs:\n")
    if not separator or not re.search(r"(?m)^  schedule:\n", triggers):
        fail("ci.yml must declare a schedule trigger and jobs")
    concurrency = re.search(r"(?m)^  group: (.+)$", triggers)
    if not concurrency or "github.event_name == 'schedule' && 'schedule'" not in concurrency[1].split(" #")[0]:
        fail("scheduled runs need their own concurrency group")
    # Every line at job-key indentation must be a plain job header, so a header
    # with a trailing comment or whitespace cannot hide inside the previous job.
    for line in re.findall(r"(?m)^  [^\s#].*$", body):
        if not re.fullmatch(r"  [A-Za-z0-9_-]+:", line):
            fail(f"unexpected job header line {line!r}")
    headers = list(re.finditer(r"(?m)^  ([A-Za-z0-9_-]+):\n", body))
    names = [header[1] for header in headers]
    if len(names) != len(set(names)):
        fail("ci.yml declares a job more than once")
    ends = [header.start() for header in headers[1:]] + [len(body)]
    jobs = {h[1]: body[h.end() : end] for h, end in zip(headers, ends)}
    if SCHEDULED_JOB not in jobs:
        fail(f"job {SCHEDULED_JOB} is missing")
    for name, job in jobs.items():
        conditions = re.findall(r"(?m)^    if: (.+)$", job)
        if name == SCHEDULED_JOB:
            if conditions:
                fail(f"job {name} must run for every trigger")
        elif len(conditions) != 1 or conditions[0] not in EXCLUDES_SCHEDULE:
            fail(f"job {name} must exclude the schedule event")
    print(f"ci-schedule: only {SCHEDULED_JOB} runs on schedule; {len(jobs) - 1} jobs excluded")


if __name__ == "__main__":
    main()
