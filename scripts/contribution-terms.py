#!/usr/bin/env python3
"""Ask each contributor once to accept the terms their work comes under.

contribution-terms.yml runs this for a pull request. Whoever hasn't accepted the
terms gets one box at the end of the description and one short comment that
points at it, and the check fails until the box is ticked. The comment then says
when that was and repeats the terms. It is the record, since the author can't change
it. The box or the record counts for every later pull request of the same account,
whether the one that holds it is open, merged or closed.

Members of the organization and bots aren't asked, drafts wait until they are
ready, and pull requests opened before INTRODUCED keep the form they came with.

Everything about the pull request is read from GitHub's API when it is needed,
since its author may be writing in the description meanwhile. Nothing of it is
ever run or printed.

Usage: contribution-terms.py [--dry-run [--introduced TIME]] NUMBER
Asks through gh, which needs GH_TOKEN, and reads GITHUB_REPOSITORY.
With --dry-run it only says what it would do, and --introduced tries another time.
"""

import argparse
from datetime import datetime, timezone
import json
import os
import re
import subprocess
import sys
import time
import urllib.parse

# Only pull requests opened from this moment on are asked, in UTC.
INTRODUCED = "2027-01-01T03:00:00Z"

# The box counts only with one of these after it, complete and unchanged. The first
# is the one we ask with. It links to the permissions at a fixed commit, so that what
# somebody accepted stays what they have read.
# - Better words for the same terms. The new sentence goes first and the earlier one
#   stays below it, so that nobody is asked again without a reason.
# - Other terms, such as a changed permission. The new sentence replaces the earlier
#   one, which must go, so that everybody is asked again.
TERMS = (
    "This and all my later contributions to Flectar Mail come under the license of the files they add or change."
    " Those to files under the AGPL also come with the"
    " [additional permissions](https://github.com/flectar/mail/blob/25818355e9c9c0c82d47269708dc62a63046dc46/LICENSING.md#additional-permissions)"
    " for Apple's App Store and TestFlight and for Slint."
    " I have the right to submit my work on these terms."
    " Where an employer or somebody else owns it, they have agreed.",
)
BOX = f"- [ ] {TERMS[0]}"

# Finds our own comments again.
MARK = "<!-- contribution-terms -->"
COMMENTER = "github-actions[bot]"
COMMENT = f"""{MARK}
Before we can merge this, please tick the box at the end of the description. It's about the license, \
and you only do it once. If something about it doesn't work for you, just tell us here."""

PAGE = 100
# GitHub takes no longer description.
LONGEST = 65_536

# The first comments of up to a hundred pull requests in one request.
FIRST_COMMENTS = """query($ids: [ID!]!) {
  nodes(ids: $ids) {
    ... on PullRequest { number comments(first: 20) { nodes { body author { __typename login } } } }
  }
}"""


class NoAnswer(Exception):
    """GitHub's API gave an error, or nothing in time."""


def gh(method: str, path: str, data: dict | None = None):
    """Ask GitHub's API. What is sent goes in as JSON, never as part of a command.
    A question is asked again after a short wait when it fails or gets no answer in
    time, a change isn't."""
    command = ["gh", "api", "--method", method, path]
    if data is not None:
        command += ["--input", "-"]
    for wait in (3, 10, None) if method == "GET" or path == "graphql" else (None,):
        try:
            result = subprocess.run(
                command, input=None if data is None else json.dumps(data), capture_output=True, text=True, timeout=30
            )
            if not result.returncode:
                return json.loads(result.stdout)
            reason = result.stderr
        except (subprocess.TimeoutExpired, ValueError) as error:
            reason = type(error).__name__
        if wait:
            time.sleep(wait)
    raise NoAnswer(f"{method} {path} failed. {' '.join(reason.split())}")


def every(ask, path: str):
    """The items of a list, from all of its pages."""
    number = 1
    while True:
        items = ask("GET", f"{path}{'&' if '?' in path else '?'}per_page={PAGE}&page={number}")
        yield from items
        if len(items) < PAGE:
            return
        number += 1


def shown(body: str) -> tuple[list[str], str]:
    """The lines GitHub shows as text, without code blocks and hidden comments, and
    the line that ends one of these if the description leaves it open."""
    lines, end = [], ""
    for line in re.split(r"\r\n|\r|\n", body):
        if end == "-->":
            end = "" if "-->" in line else end
        elif end:
            fence = re.fullmatch(r" {0,3}(`{3,}|~{3,})[ \t]*", line)
            end = "" if fence and fence[1].startswith(end) else end
        elif fence := re.match(r" {0,3}(?:(`{3,})[^`]*$|(~{3,}))", line):
            end = fence[1] or fence[2]
        elif re.match(r" {0,3}<!--", line):
            end = "" if "-->" in line else "-->"
        else:
            lines.append(line)
    return lines, end


def box(body: str) -> tuple[str, str | None]:
    """Whether the description has the box "ticked", "open" or not at all, "missing",
    and which of TERMS stands after it."""
    ticked, unticked = [], []
    for line in shown(body)[0]:
        # More than three spaces before it make it code, and a quote starts with ">".
        # The end is cut off first, as a pattern for it would take minutes on a long
        # run of spaces.
        found = re.fullmatch(r" {0,3}[-*+][ \t]{1,4}\[([ xX])\][ \t]+(.*)", line.rstrip(" \t"))
        if found and found[2] in TERMS:
            (unticked if found[1] == " " else ticked).append(found[2])
    if ticked:
        return "ticked", ticked[0]
    return ("open", unticked[0]) if unticked else ("missing", None)


def with_box(body: str) -> str:
    """The description as it is, with the box after it."""
    if not body.strip():
        return f"{BOX}\n"
    newline = "\r\n" if "\r\n" in body else "\n"
    end = shown(body)[1]
    return body + (newline + end if end else "") + newline * 2 + BOX + newline


def record(author: str, day: datetime, sentence: str) -> str:
    """What our comment says once the box is ticked, with the sentence that was ticked.
    The code marks keep the name from notifying anybody."""
    return (
        f"{MARK}\nAccepted by `{author}` on {day.day} {day:%B %Y}.\n\n> {sentence}\n\n"
        "If that isn't right, just tell us here."
    )


def is_record(comment: str) -> bool:
    """Whether a comment of ours says that terms which still count were accepted."""
    return MARK in comment and any(f"> {terms}" in comment.splitlines() for terms in TERMS)


def accepted_in(ask, repository: str, author: str, number: int, introduced: str) -> int | None:
    """Another pull request in which the author has accepted the terms.

    This is the list of the author's issues and pull requests, not GitHub's search,
    whose index lags behind and which gives no more than 1,000 results. The records
    are only looked for when no description has the ticked box."""
    creator = urllib.parse.quote(author, safe="")
    asked = []
    for item in every(ask, f"repos/{repository}/issues?creator={creator}&state=all"):
        if "pull_request" not in item or item["number"] == number:
            continue
        if box(item["body"] or "")[0] == "ticked":
            return item["number"]
        if item["created_at"] >= introduced:
            asked.append(item["node_id"])
    for start in range(0, len(asked), PAGE):
        variables = {"ids": asked[start:start + PAGE]}
        for pull in ask("POST", "graphql", {"query": FIRST_COMMENTS, "variables": variables})["data"]["nodes"]:
            for comment in pull["comments"]["nodes"]:
                # Here the workflow's account has no "[bot]" after its name.
                by_us = comment["author"] == {"__typename": "Bot", "login": COMMENTER.removesuffix("[bot]")}
                if by_us and is_record(comment["body"]):
                    return pull["number"]
    return None


def ours(ask, repository: str, pull: dict) -> bool:
    """Whether the author belongs to the organization. GitHub doesn't show a private
    membership in the association, so an administrator counts by the role as well."""
    if pull["author_association"] in ("OWNER", "MEMBER"):
        return True
    author = urllib.parse.quote(pull["user"]["login"], safe="")
    return ask("GET", f"repos/{repository}/collaborators/{author}/permission")["permission"] == "admin"


def check(
    repository: str, number: int, ask=gh, dry_run: bool = False, introduced: str = INTRODUCED,
    today: datetime | None = None,
) -> tuple[bool, str]:
    """Whether the check passes, and the line that says why."""
    path = f"repos/{repository}/pulls/{number}"
    pull = ask("GET", path)
    if pull["state"] != "open":
        return True, "This pull request is closed, so nothing is asked."
    if pull["draft"]:
        return True, "This is a draft. The terms are asked for once it is ready for review."
    if pull["user"]["type"] == "Bot":
        return True, "Bots aren't asked."
    # Both times are UTC in the same form, so they compare as text.
    if pull["created_at"] < introduced:
        return True, "Opened before this check was introduced, so it keeps the form it came with."

    accepted_here = True, "The terms are accepted in this pull request."
    comments = f"repos/{repository}/issues/{number}/comments"
    own = [
        each for each in every(ask, comments)
        if (each["user"] or {}).get("login") == COMMENTER and MARK in (each["body"] or "")
    ]
    if any(is_record(each["body"]) for each in own):
        return accepted_here
    # The one that asks. A record of terms that no longer count stays as it is.
    asking = next((each for each in own if "\nAccepted by " not in each["body"].replace("\r", "")), None)

    def change(method: str, where: str, body: str, what: str):
        if dry_run:
            print(f"Would {what}.")
        else:
            ask(method, where, {"body": body})

    def write_record(sentence: str):
        text = record(pull["user"]["login"], today or datetime.now(timezone.utc), sentence)
        if asking:
            change("PATCH", f"repos/{repository}/issues/comments/{asking['id']}", text, "turn the comment into the record")
        else:
            change("POST", comments, text, "write the record")

    state, sentence = box(pull["body"] or "")
    if state == "ticked":
        write_record(sentence)
        return accepted_here
    if ours(ask, repository, pull):
        return True, "Members of the organization aren't asked."
    if earlier := accepted_in(ask, repository, pull["user"]["login"], number, introduced):
        return True, f"The terms were accepted in #{earlier}."

    # Read again right before the change, so that nothing the author has written
    # since is lost.
    body = ask("GET", path)["body"] or ""
    state, sentence = box(body)
    if state == "ticked":
        write_record(sentence)
        return accepted_here
    if state == "missing":
        longer = with_box(body)
        if len(longer) > LONGEST:
            return False, (
                "The description is so long that the box about the license doesn't fit below it."
                f" Please shorten it by {len(longer) - LONGEST} characters or more."
            )
        change("PATCH", path, longer, "add the box to the end of the description")
    if not asking:
        change("POST", comments, COMMENT, "write the comment")
    return False, "Please tick the box about the license at the end of the description. You only do it once."


def main() -> int:
    parser = argparse.ArgumentParser(description="Ask for the contribution terms once.")
    parser.add_argument("number", type=int)
    parser.add_argument("--dry-run", action="store_true", help="only say what would be done")
    parser.add_argument("--introduced", metavar="TIME", help="with --dry-run, another time than INTRODUCED")
    arguments = parser.parse_args()
    if arguments.introduced and not arguments.dry_run:
        parser.error("--introduced goes with --dry-run")
    try:
        passed, line = check(
            os.environ["GITHUB_REPOSITORY"], arguments.number,
            dry_run=arguments.dry_run, introduced=arguments.introduced or INTRODUCED,
        )
    except NoAnswer as error:
        print(f"Reason: {error}")
        passed, line = False, (
            "GitHub didn't answer, so this check couldn't finish. Push or edit the description to run it again."
        )
    print(line if passed or arguments.dry_run else f"::error title=Contribution terms::{line}")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(f"{line}\n")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
