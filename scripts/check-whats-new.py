#!/usr/bin/env python3
"""Names each language in which a text of the What's new page is missing.

    scripts/check-whats-new.py

Run it before a release is tagged. The page (ui/whats-new.slint and its dialog)
opens once by itself after an update, and a text without a translation shows in
English there. Weblate brings the translations after the texts are on main, so
this is no test of a change. It ends with 1 if a text is missing somewhere.

It also says which version the page is about, and whether that is the app's.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ("ui/whats-new.slint", "ui/dialogs/whats-new-dialog.slint")
CATALOG = "LC_MESSAGES/flectar-mail.po"


def unquoted(lines):
    text = "".join(re.search(r'"(.*)"', line).group(1) for line in lines)
    return re.sub(r"\\(.)", lambda found: {"n": "\n", "t": "\t"}.get(found.group(1), found.group(1)), text)


def entries(text):
    """Each text of a catalog, where it is used and its translation, which is
    empty for one that is missing or only guessed at."""
    for block in re.split(r"\n\s*\n", text):
        lines = [line for line in block.splitlines() if not line.startswith("#~")]
        parts, part = {}, None
        for line in lines:
            if named := re.match(r"(msgid|msgstr) ", line):
                part = parts.setdefault(named.group(1), [])
            elif not line.startswith('"'):
                part = None
            if part is not None:
                part.append(line)
        if "msgid" in parts:
            used = [place for line in lines if line.startswith("#: ") for place in line[3:].split()]
            fuzzy = any(line.startswith("#,") and "fuzzy" in line for line in lines)
            yield unquoted(parts["msgid"]), used, "" if fuzzy else unquoted(parts.get("msgstr", ['""']))


def main():
    page = re.search(r'version: "([^"]+)"', (ROOT / SOURCES[0]).read_text(encoding="utf-8")).group(1)
    app = re.search(r'(?m)^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(encoding="utf-8")).group(1)
    print(f"The page is about {page}, and the app calls itself {app}.")
    template = (ROOT / "lang/flectar-mail.pot").read_text(encoding="utf-8")
    texts = [text for text, used, _ in entries(template) if any(place.startswith(SOURCES) for place in used)]
    if not texts:
        sys.exit("lang/flectar-mail.pot has none of the page's texts. Run scripts/update-translation-template.sh.")
    language = (ROOT / "src/ui_language.rs").read_text(encoding="utf-8")
    unfinished = re.findall(r'"(\w+)"', re.search(r"CATALOGS_IN_PROGRESS: [^=]+= \[([^\]]*)\]", language).group(1))
    missing = 0
    for catalog in sorted((ROOT / "lang").glob(f"*/{CATALOG}")):
        name = catalog.parts[-3]
        if name in unfinished:
            continue
        translated = {text: translation for text, _, translation in entries(catalog.read_text(encoding="utf-8"))}
        without = [text for text in texts if not translated.get(text)]
        missing += len(without)
        print(f"{name}: {'all' if not without else len(texts) - len(without)} of {len(texts)} texts")
        for text in without:
            print(f"    {text}")
    sys.exit(1 if missing else 0)


if __name__ == "__main__":
    main()
