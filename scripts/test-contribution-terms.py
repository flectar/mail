#!/usr/bin/env python3
"""Check contribution-terms.py against made-up answers of GitHub's API, and the
workflow that runs it."""

import contextlib
from datetime import datetime, timezone
import hashlib
import importlib.util
import io
from pathlib import Path
import re
import subprocess
import sys
import time
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

sys.dont_write_bytecode = True
SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
WORKFLOWS = ROOT / ".github/workflows"
WORKFLOW = WORKFLOWS / "contribution-terms.yml"
spec = importlib.util.spec_from_file_location("contribution_terms", SCRIPTS / "contribution-terms.py")
terms = importlib.util.module_from_spec(spec)
spec.loader.exec_module(terms)

REPOSITORY = "flectar/mail"
INTRODUCED = "2027-01-01T12:00:00Z"
OPEN, TICKED = terms.BOX, terms.BOX.replace("[ ]", "[x]")
SENTENCE = terms.TERMS[0]
TODAY = datetime(2027, 1, 2, 9, 30, tzinfo=timezone.utc)
RECORD = f"""{terms.MARK}
Accepted by `someone` on 2 January 2027.

> {SENTENCE}

If that isn't right, just tell us here."""
# The section "Additional permissions" of LICENSING.md, as the box links to it. See
# test_the_terms_link_to_the_permissions_as_they_are.
PERMISSIONS_COMMIT = "25818355e9c9c0c82d47269708dc62a63046dc46"
PERMISSIONS_SHA256 = "91689ab947558825ee63d575447cb3014c846ed47f9177b0d4253c76a4b6a4dd"
EARLIER_FORM = """## Contribution and licensing

- [x] I have the right to submit this work. If an employer or another entity owns it, I have obtained the required authorization.
- [x] My contribution comes with the additional permissions in LICENSING.md, for Apple's App Store and TestFlight and for Slint.
"""


def pull(number=7, body="## Summary\n\nA fix.\n", login="someone", **changes):
    return {
        "number": number, "state": "open", "draft": False, "body": body,
        "created_at": "2027-01-02T08:00:00Z", "author_association": "FIRST_TIME_CONTRIBUTOR",
        "user": {"login": login, "type": "User"}, **changes,
    }


class GitHub:
    """Answers as GitHub's API does, and keeps what is changed."""

    def __init__(self, *pulls, issues=(), comments=(), admins=()):
        self.pulls = {each["number"]: each for each in pulls}
        self.issues, self.admins = list(issues), admins
        # By pull request. Those given are in number 7.
        self.comments = {7: [{"id": place, "body": body, "user": {"login": login}} for place, (login, body) in enumerate(comments)]}
        self.changes, self.questions = [], []
        # What the author does between our first and our second look.
        self.meanwhile = None
        self.looks = 0

    def __call__(self, method, path, data=None):
        url = urlsplit(path)
        query = {name: values[0] for name, values in parse_qs(url.query).items()}
        place = url.path.removeprefix(f"repos/{REPOSITORY}/")
        if method == "GET" or path == "graphql":
            self.questions.append(place)
        if method == "GET" and (found := re.fullmatch(r"pulls/(\d+)", place)):
            self.looks += 1
            if self.looks == 2 and self.meanwhile is not None:
                self.pulls[int(found[1])]["body"] = self.meanwhile
            return dict(self.pulls[int(found[1])])
        if method == "GET" and place == "issues":
            assert query["state"] == "all", query
            of_author = [
                {
                    "number": each["number"], "body": each["body"], "pull_request": {},
                    "created_at": each["created_at"], "node_id": f"PR_{each['number']}",
                }
                for each in sorted(self.pulls.values(), key=lambda each: -each["number"])
                if each["user"]["login"] == query["creator"]
            ] + self.issues
            return self.page(of_author, query)
        if method == "GET" and (found := re.fullmatch(r"issues/(\d+)/comments", place)):
            return self.page(self.comments.get(int(found[1]), []), query)
        if (method, path) == ("POST", "graphql"):
            assert data["query"] == terms.FIRST_COMMENTS
            ids = data["variables"]["ids"]
            assert len(ids) <= 100, "GitHub takes no more at once"
            return {"data": {"nodes": [self.first_comments(int(each.removeprefix("PR_"))) for each in ids]}}
        if method == "GET" and (found := re.fullmatch(r"collaborators/([^/]+)/permission", place)):
            return {"permission": "admin" if found[1] in self.admins else "read"}
        self.changes.append((method, place, data))
        if method == "PATCH" and (found := re.fullmatch(r"pulls/(\d+)", place)):
            self.pulls[int(found[1])].update(data)
            return {}
        if method == "POST" and (found := re.fullmatch(r"issues/(\d+)/comments", place)):
            comment = {"id": 1000 + len(self.changes), "body": data["body"], "user": {"login": terms.COMMENTER}}
            self.comments.setdefault(int(found[1]), []).append(comment)
            return {}
        if method == "PATCH" and (found := re.fullmatch(r"issues/comments/(\d+)", place)):
            [comment] = [each for all in self.comments.values() for each in all if each["id"] == int(found[1])]
            comment.update(data)
            return {}
        raise AssertionError(f"{method} {path}")

    def first_comments(self, number):
        """As GraphQL gives them, where a bot's name has no "[bot]"."""
        nodes = []
        for each in self.comments.get(number, [])[:20]:
            login = each["user"]["login"]
            kind = "Bot" if login.endswith("[bot]") else "User"
            nodes.append({"body": each["body"], "author": {"__typename": kind, "login": login.removesuffix("[bot]")}})
        return {"number": number, "comments": {"nodes": nodes}}

    @staticmethod
    def page(items, query):
        size, number = int(query["per_page"]), int(query["page"])
        assert size <= 100, "GitHub gives no more at once"
        return items[size * (number - 1):size * number]


class Asking(unittest.TestCase):
    def check(self, github, number=7, **how):
        self.output = io.StringIO()
        with contextlib.redirect_stdout(self.output):
            return terms.check(REPOSITORY, number, github, introduced=INTRODUCED, today=TODAY, **how)

    def assertQuiet(self, github, fragment, number=7):
        passed, line = self.check(github, number)
        self.assertTrue(passed, line)
        self.assertIn(fragment, line)
        self.assertEqual(github.changes, [])

    def assertRecorded(self, github, method):
        """It passes, and the only change is our comment, which is now the record."""
        passed, line = self.check(github)
        self.assertTrue(passed)
        self.assertIn("accepted in this pull request", line)
        self.assertEqual([(change[0], change[2]) for change in github.changes], [(method, {"body": RECORD})])
        github.changes.clear()

    def assertAsked(self, github, box=True, comment=True):
        passed, line = self.check(github)
        self.assertFalse(passed)
        self.assertIn("tick the box", line)
        self.assertEqual([change[0] for change in github.changes], ["PATCH"] * box + ["POST"] * comment)

    def test_from_the_first_pull_request_to_the_second(self):
        github = GitHub(pull())
        self.assertAsked(github)
        self.assertEqual(github.pulls[7]["body"], f"## Summary\n\nA fix.\n\n\n{OPEN}\n")
        self.assertEqual(github.comments[7][0]["body"], terms.COMMENT)
        # A push before the tick finds both there.
        github.changes.clear()
        self.assertAsked(github, box=False, comment=False)
        github.pulls[7]["body"] = github.pulls[7]["body"].replace("- [ ]", "- [x]")
        self.assertRecorded(github, "PATCH")
        self.assertEqual([each["body"] for each in github.comments[7]], [RECORD])
        # The date stays, and so does the record.
        self.assertQuiet(github, "accepted in this pull request")
        github.pulls[8] = pull(8)
        self.assertQuiet(github, "accepted in #7", number=8)
        # The author empties the first description later.
        github.pulls[7]["body"] = None
        self.assertQuiet(github, "accepted in #7", number=8)
        self.assertQuiet(github, "accepted in this pull request")

    def test_ticked_before_we_have_written_anything(self):
        self.assertRecorded(GitHub(pull(body=TICKED)), "POST")

    def test_a_record_of_terms_that_no_longer_count(self):
        earlier = RECORD.replace(SENTENCE, "Other terms.")
        github = GitHub(pull(), comments=[(terms.COMMENTER, earlier)])
        self.assertAsked(github)
        github.changes.clear()
        github.pulls[7]["body"] = TICKED
        self.assertRecorded(github, "PATCH")
        self.assertEqual([each["body"] for each in github.comments[7]], [earlier, RECORD])

    def test_the_record_quotes_the_sentence_that_was_ticked(self):
        with patch.object(terms, "TERMS", ("Better words.", SENTENCE)), patch.object(terms, "BOX", "- [ ] Better words."):
            github = GitHub(pull(body=f"- [ ] Better words.\n{TICKED}"), pull(8))
            self.assertRecorded(github, "POST")
            # Ticked between our two looks.
            github = GitHub(pull(body=OPEN), pull(8), comments=[(terms.COMMENTER, terms.COMMENT)])
            github.meanwhile = TICKED
            self.assertRecorded(github, "PATCH")
            # The record of each sentence counts from elsewhere, without the description.
            github.pulls[7]["body"] = None
            self.assertQuiet(github, "accepted in #7", number=8)
            github.comments[7][0]["body"] = RECORD.replace(SENTENCE, "Better words.")
            self.assertQuiet(github, "accepted in #7", number=8)

    def test_a_record_somebody_else_wrote(self):
        github = GitHub(pull(), pull(8), comments=[("someone", RECORD), ("github-actions", RECORD)])
        self.assertAsked(github)
        github = GitHub(pull(), pull(8))
        github.comments[8] = [{"id": 1, "body": RECORD, "user": {"login": "github-actions"}}]
        self.assertAsked(github)

    def test_a_question_alone_is_no_record(self):
        github = GitHub(pull(), pull(8))
        github.comments[8] = [{"id": 1, "body": terms.COMMENT, "user": {"login": terms.COMMENTER}}]
        self.assertAsked(github)

    def test_records_take_one_request_for_a_hundred_pull_requests(self):
        early = [pull(number, None, created_at="2026-12-01T00:00:00Z") for number in range(1000, 1300)]
        github = GitHub(pull(), *[pull(number, None) for number in range(100, 250)], *early)
        github.comments[100] = [{"id": 1, "body": RECORD, "user": {"login": terms.COMMENTER}}]
        self.assertQuiet(github, "accepted in #100")
        self.assertEqual(github.questions.count("graphql"), 2)
        # None at all when a description has the box.
        github = GitHub(pull(), pull(8), pull(3, TICKED))
        self.assertQuiet(github, "accepted in #3")
        self.assertNotIn("graphql", github.questions)

    def test_a_description_without_room_for_the_box(self):
        room = terms.LONGEST - len(terms.with_box("x")) + 1
        github = GitHub(pull(body="x" * (room + 5)))
        passed, line = self.check(github)
        self.assertFalse(passed)
        self.assertIn("shorten it by 5 characters", line)
        self.assertEqual(github.changes, [])
        self.assertAsked(GitHub(pull(body="x" * room)))

    def test_accepted_in_an_open_merged_or_closed_one(self):
        for state in ("open", "closed"):
            with self.subTest(state):
                self.assertQuiet(GitHub(pull(), pull(3, TICKED, state=state)), "accepted in #3")

    def test_what_somebody_else_accepted(self):
        self.assertAsked(GitHub(pull(), pull(3, TICKED, login="another")))

    def test_a_ticked_box_in_an_issue(self):
        self.assertAsked(GitHub(pull(), issues=[{"number": 2, "body": TICKED}]))

    def test_an_author_with_more_pull_requests_than_one_page(self):
        many = [pull(number, None) for number in range(100, 450)]
        self.assertQuiet(GitHub(pull(), *many, pull(3, TICKED)), "accepted in #3")
        # Exactly one full page, and nothing after it.
        self.assertAsked(GitHub(pull(), *many[:99]))

    def test_those_who_are_not_asked(self):
        for changes, fragment in [
            ({"author_association": "MEMBER"}, "Members"),
            ({"author_association": "OWNER"}, "Members"),
            ({"user": {"login": "weblate[bot]", "type": "Bot"}}, "Bots"),
            ({"draft": True}, "draft"),
            ({"state": "closed"}, "closed"),
            ({"created_at": "2027-01-01T11:59:59Z"}, "before this check was introduced"),
            ({"created_at": "2026-12-29T20:11:06Z", "body": EARLIER_FORM}, "before this check was introduced"),
        ]:
            with self.subTest(fragment):
                self.assertQuiet(GitHub(pull(**changes)), fragment)

    def test_an_administrator_whose_membership_is_not_shown(self):
        for association in ("CONTRIBUTOR", "COLLABORATOR", "NONE"):
            with self.subTest(association):
                self.assertQuiet(GitHub(pull(author_association=association), admins=["someone"]), "Members")

    def test_opened_at_the_very_moment(self):
        self.assertAsked(GitHub(pull(created_at=INTRODUCED)))

    def test_a_draft_is_asked_once_it_is_ready(self):
        github = GitHub(pull(draft=True))
        self.assertQuiet(github, "draft")
        github.pulls[7]["draft"] = False
        self.assertAsked(github)

    def test_the_earlier_form_is_not_the_new_box(self):
        self.assertAsked(GitHub(pull(body=EARLIER_FORM)))

    def test_what_the_author_writes_meanwhile_stays(self):
        github = GitHub(pull())
        github.meanwhile = "## Summary\r\n\r\nA fix, now explained."
        self.assertAsked(github)
        self.assertEqual(github.pulls[7]["body"], f"{github.meanwhile}\r\n\r\n{OPEN}\r\n")

    def test_the_author_ticks_it_meanwhile(self):
        github = GitHub(pull(body=OPEN))
        github.meanwhile = TICKED
        self.assertRecorded(github, "POST")

    def test_a_run_that_was_cut_off_before_the_comment(self):
        self.assertAsked(GitHub(pull(body=OPEN)), box=False)

    def test_the_comment_is_found_among_many(self):
        others = [("someone", "Thanks!")] * 120
        self.assertAsked(GitHub(pull(), comments=[*others, (terms.COMMENTER, terms.COMMENT)]), comment=False)
        # Somebody who quotes ours hasn't written it.
        self.assertAsked(GitHub(pull(), comments=[("someone", terms.COMMENT)]))

    def test_only_saying_it(self):
        github = GitHub(pull())
        self.assertFalse(self.check(github, dry_run=True)[0])
        self.assertEqual(github.changes, [])
        self.assertIn("Would add the box", self.output.getvalue())
        self.assertIn("Would write the comment", self.output.getvalue())
        github = GitHub(pull(body=TICKED), comments=[(terms.COMMENTER, terms.COMMENT)])
        self.assertTrue(self.check(github, dry_run=True)[0])
        self.assertEqual(github.changes, [])
        self.assertIn("Would turn the comment into the record", self.output.getvalue())

    def test_the_output_repeats_nothing_from_the_pull_request(self):
        github = GitHub(pull(body="::error::Mine", title="::error::Mine"))
        _, line = self.check(github)
        self.assertNotIn("Mine", line + self.output.getvalue())


class Box(unittest.TestCase):
    def test_states(self):
        for name, body, state in [
            ("empty", "", "missing"),
            ("ours", OPEN, "open"),
            ("ticked", TICKED, "ticked"),
            ("a capital X", TICKED.replace("[x]", "[X]"), "ticked"),
            ("another list mark", TICKED.replace("- ", "* ", 1), "ticked"),
            ("CRLF", f"Text\r\n\r\n{TICKED}\r\n\r\nMore", "ticked"),
            ("spaces after it", f"{TICKED}  ", "ticked"),
            ("indented a little", f"   {TICKED}", "ticked"),
            ("indented so far that it is code", f"Text\n\n    {TICKED}", "missing"),
            ("in a quote", f"> {TICKED}", "missing"),
            ("in a code block", f"```\n{TICKED}\n```", "missing"),
            ("in another kind of code block", f"~~~md\n```\n{TICKED}\n~~~", "missing"),
            ("after a code block", f"```rust\nlet x = 1;\n```\n{TICKED}", "ticked"),
            ("after a longer code block", f"````\n```\n````\n{TICKED}", "ticked"),
            ("after code within a line", f"```x``` is code\n{TICKED}", "ticked"),
            ("in a hidden comment", f"<!--\n{TICKED}\n-->", "missing"),
            ("after a hidden comment", f"<!-- Hello -->\n{TICKED}", "ticked"),
            ("twice, once ticked", f"{OPEN}\n\n{TICKED}", "ticked"),
            ("twice, not ticked", f"{OPEN}\n{OPEN}", "open"),
            ("the sentence without a box", SENTENCE, "missing"),
            ("cut short", TICKED.rsplit(" Where", 1)[0], "missing"),
            ("with a word more", f"{TICKED} Not for files under platform.", "missing"),
            ("with other words", TICKED.replace("all my later", "none of my later"), "missing"),
            ("struck out", TICKED.replace(SENTENCE, f"~~{SENTENCE}~~"), "missing"),
            ("the earlier form", EARLIER_FORM, "missing"),
        ]:
            with self.subTest(name):
                self.assertEqual(terms.box(body), (state, None if state == "missing" else SENTENCE))

    def test_no_description_takes_long(self):
        """Anybody can write one, and each run looks at all of an author's."""
        many = 65_000
        for name, body in {
            "spaces": f"- [x] a{' ' * many}b",
            "spaces only": f"- [x]{' ' * many}",
            "tabs and spaces": f"- [x] a{chr(9) + ' '}" * (many // 9),
            "backticks": "`" * many + "x`",
            "backticks and spaces": f"```\n{'`' * (many // 2)}{' ' * (many // 2)}x",
            "tildes": f"~~~\n{'~' * many}x",
            "short fences": "```\n" * (many // 4),
            "hidden comments": "<!--\n" * (many // 5),
            "comment signs": "<!-" * (many // 3),
            "blank lines": "\r\n" * (many // 2),
            "boxes": "- [x] a\n" * (many // 8),
        }.items():
            with self.subTest(name):
                start = time.process_time()
                terms.with_box(body)
                self.assertNotEqual(terms.box(body)[0], "ticked")
                self.assertLess(time.process_time() - start, 0.5)
        self.assertEqual(terms.box(TICKED + " " * many)[0], "ticked")

    def test_the_added_box_is_seen_after_everything(self):
        for name, body in {
            "nothing": "", "a blank line": "\r\n", "text": "A fix.", "a list": "- one\n- two",
            "an open code block": "Log:\n```\nerror", "an open longer one": "~~~~ text\n~~~\nerror",
            "an open hidden comment": "<!-- Describe it", "a ticked box in code": f"```\n{TICKED}\n```",
            "CRLF": "One\r\n\r\n```\r\nerror",
        }.items():
            with self.subTest(name):
                result = terms.with_box(body)
                self.assertEqual(terms.box(result)[0], "open")
                self.assertTrue(result.startswith(body.rstrip() if not body.strip() else body))
                self.assertEqual(terms.box(result.replace(OPEN, TICKED))[0], "ticked")

    def test_an_empty_description_gets_the_box_alone(self):
        for body in ("", "  \r\n"):
            self.assertEqual(terms.with_box(body), f"{OPEN}\n")

    def test_the_words_we_ask_with_are_one_line(self):
        for sentence in terms.TERMS:
            self.assertEqual(sentence, " ".join(sentence.split()))
        self.assertRegex(terms.INTRODUCED, r"\A\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ\Z")


class Asked(unittest.TestCase):
    """How GitHub's API is asked."""

    def answers(self, *answers):
        results = [subprocess.CompletedProcess([], code, output, "no") for code, output in answers]
        return patch.object(terms.subprocess, "run", side_effect=results)

    def test_a_description_is_sent_as_data(self):
        body = '"; $(touch x) `y` --input /etc/passwd'
        with self.answers((0, "{}")) as run:
            terms.gh("PATCH", "repos/x/y/pulls/1", {"body": body})
        self.assertNotIn(body, " ".join(run.call_args.args[0]))
        self.assertEqual(terms.json.loads(run.call_args.kwargs["input"]), {"body": body})

    def test_a_question_is_asked_again_and_a_change_is_not(self):
        with patch.object(terms.time, "sleep"):
            with self.answers((1, ""), (0, "[1]")):
                self.assertEqual(terms.gh("GET", "x"), [1])
            for method, path, times in (("GET", "x", 3), ("POST", "graphql", 3), ("POST", "x", 1), ("PATCH", "x", 1)):
                late = subprocess.TimeoutExpired("gh", 30)
                for failure in ([subprocess.CompletedProcess([], 1, "", "no")], [subprocess.CompletedProcess([], 0, "<html>", "")], late):
                    side_effect = failure * 3 if isinstance(failure, list) else failure
                    with (
                        self.subTest(f"{method} {path} {failure}"),
                        patch.object(terms.subprocess, "run", side_effect=side_effect) as run,
                        self.assertRaises(terms.NoAnswer),
                    ):
                        terms.gh(method, path)
                    self.assertEqual(run.call_count, times)

    def test_no_answer_ends_in_a_plain_sentence(self):
        output = io.StringIO()
        with (
            patch.object(terms, "check", side_effect=terms.NoAnswer("GET x failed. no")),
            patch.object(sys, "argv", ["contribution-terms.py", "7"]),
            patch.dict(terms.os.environ, {"GITHUB_REPOSITORY": REPOSITORY}),
            contextlib.redirect_stdout(output),
        ):
            terms.os.environ.pop("GITHUB_STEP_SUMMARY", None)
            self.assertEqual(terms.main(), 1)
        reason, line = output.getvalue().splitlines()
        self.assertEqual(reason, "Reason: GET x failed. no")
        self.assertTrue(line.startswith("::error title=Contribution terms::GitHub didn't answer"))


class Workflow(unittest.TestCase):
    TEXT = WORKFLOW.read_text(encoding="utf-8")
    SETTINGS = "\n".join(line for line in TEXT.splitlines() if not line.lstrip().startswith("#"))

    def test_no_other_workflow_has_this_event(self):
        """GitHub's policy may allow it for one file only, and each use needs the same care."""
        using = [
            path.name for path in sorted(WORKFLOWS.glob("*.y*ml"))
            if re.search(r"^[^#]*\bpull_request_target\b", path.read_text(encoding="utf-8"), re.MULTILINE)
        ]
        self.assertEqual(using, [WORKFLOW.name])

    def test_nothing_of_the_pull_request_is_fetched_or_run(self):
        for word in ("ref:", "repository:", "head", "secrets", "body", "title", "login", "allow-unsafe"):
            self.assertNotIn(word, self.SETTINGS)
        commands = re.findall(r"^ +(?:- )?run: (.*)$", self.SETTINGS, re.MULTILINE)
        self.assertEqual(commands, ['python3 scripts/contribution-terms.py "$NUMBER"'])
        self.assertIn("persist-credentials: false", self.SETTINGS)

    def test_it_may_write_to_pull_requests_only(self):
        self.assertIn("\npermissions: {}\n", self.SETTINGS)
        self.assertEqual(re.findall(r"([a-z-]+): write", self.SETTINGS), ["pull-requests"])

    def test_a_tick_a_push_and_the_end_of_a_draft_start_it(self):
        for kind in ("opened", "reopened", "ready_for_review", "synchronize", "edited"):
            self.assertRegex(self.SETTINGS, rf"types: \[.*\b{kind}\b.*\]")


class Pages(unittest.TestCase):
    def test_the_template_leaves_the_box_to_the_script(self):
        template = (ROOT / ".github/pull_request_template.md").read_text(encoding="utf-8")
        self.assertNotRegex(template, r"\[[ xX]\]")
        self.assertEqual(terms.box(terms.with_box(template))[0], "open")

    def test_the_terms_link_to_the_permissions_as_they_are(self):
        """The box covers later contributions too, so it links to the permissions at a
        fixed commit."""
        licensing = (ROOT / "LICENSING.md").read_text(encoding="utf-8")
        section = re.search(r"^## Additional permissions\n.*?(?=^## )", licensing, re.MULTILINE | re.DOTALL)
        self.assertEqual(
            hashlib.sha256(section[0].encode()).hexdigest(), PERMISSIONS_SHA256,
            'The section "Additional permissions" of LICENSING.md has changed, so TERMS needs a new sentence that'
            " links to the commit with the change, and PERMISSIONS_COMMIT and PERMISSIONS_SHA256 go along with it."
            " The comment above TERMS says whether the earlier sentence stays, which it must not after a changed permission.",
        )
        self.assertIn(f"/blob/{PERMISSIONS_COMMIT}/LICENSING.md#additional-permissions)", SENTENCE)

    def test_the_linked_section_is_there(self):
        self.assertIn("\n## Contribution licensing\n", (ROOT / "CONTRIBUTING.md").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
