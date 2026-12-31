#!/usr/bin/env python3
"""Keeps the app's looks behind one line (docs/design-system.md, Looks).

A look is a folder in ui/looks with the values, the font, a face for each
control and the icons by role. A build takes one as the `look` library, and
the rest of the UI reaches it through the files that hand it on, so nothing
else has to know which look it is. This fails when

- a view or a control names an icon's file instead of its role, `Icons.archive`,
- a look's list of icons doesn't match the files of its icon set in ui/icons,
- an icon with a direction has no drawing for an interface that goes from right
  to left, or one that isn't its reflection,
- a file imports from a look's folder, or from the `look` library, instead of
  from the files that hand it on,
- a file of the UI takes Slint's own scroll view or list, whose bars no look
  draws, instead of ui/scroll-view.slint's,
- a part of the UI keeps its sides in a language that reads from right to left
  by the property Slint knows it by, instead of through
  ui/components/left-to-right.slint,
- a text of the UI takes the red of a fill, too dark to read on a dark ground,
  instead of the look's red for text,
- a dialog dims what is behind it and lays no `InputShield` over that, so the
  wheel would still scroll it,
- a face handles the pointer, the keyboard or the accessibility tree, which
  are its control's to handle,
- a look lacks a file, a face, a value or an icon the default look has, or
  gives one other properties,
- a look that shows the system's symbols has no symbol for an icon, or none
  that the oldest systems the app runs on have,
- a `slint!` test that draws the app's UI names no look,
- slint-project.json names another folder than the default look's.

--fix writes each look's list of icons, the reflections of those with a
direction, the Rust that sets a look's icons to the system's symbols, and turns
each icon named by file into its role.
"""
import json
import os
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
UI = ROOT / "ui"
LOOKS = UI / "looks"
DEFAULT = LOOKS / "flectar"
ENTRY = UI / "look.slint"
# The files that hand a look on, the only ones to import from the library.
HANDS_ON = {ENTRY, UI / "look-parts.slint", UI / "look-host.slint", UI / "design-system.slint",
            UI / "scroll-view.slint", UI / "typography.slint", UI / "typeface.slint"}
# Each look's icon set, a folder in ui/icons. The default look's names the roles.
ICON_SETS = {"flectar": "lucide", "windows": "fluent", "material": "material", "apple": "lucide"}
# A look that draws its set in one weight: a filled role shows its outline
# wherever the set has one. It names the marks that stay filled, since being
# filled is how they say that something is on.
ONE_WEIGHT = {"apple": {"bell", "screen-full", "star"}}
# The destinations as the navigation at the bottom of a phone shows them, each
# by the icon it is the filled drawing of. It is that drawing in every look:
# iOS fills the glyphs of a tab bar, so a look in ONE_WEIGHT keeps these filled
# as well.
NAV_GLYPHS = {"nav-mail": "mail", "nav-calendar": "calendar", "nav-files": "files",
              "nav-contacts": "contacts"}
# A look that shows the system's own symbols where the app runs on that
# system. Its icons are inputs that start as its set's drawings, its
# host.slint hands them to the Rust code, and its table says which symbol
# each shows. --fix writes the Rust that sets them, the file named here.
SYSTEM_SYMBOLS = {"apple": ROOT / "src" / "look" / "apple" / "roles.rs"}
SYMBOL_TABLE = "symbols.tsv"
# The SF Symbols release of the oldest systems the app runs on, macOS 14.0
# and iOS 17.0. Each icon's last symbol is from that release or an older one.
OLDEST_SYMBOLS = (2023, 0)
SYMBOL = re.compile(r"([a-z0-9]+(?:\.[a-z0-9]+)*) ([0-9]{4})(?:\.([0-9]+))?")
# A symbol with one of these in its name keeps its side from right to left. The
# system turns one named by its direction around, such as chevron.backward.
SYMBOL_SIDES = {"left", "right"}
LUCIDE = UI / "icons" / ICON_SETS[DEFAULT.name]
FAMILIES = {"outline": "", "filled": "-filled"}
# The icons with a direction, such as an arrow back or a reply. They show the
# other way around in a language that reads from right to left
# (docs/design-system.md, Right to left). --fix writes the reflections to the
# set's rtl folder.
DIRECTIONAL = {"arrow-left", "chevron-left", "chevron-right", "external-link", "folder-move",
               "forward", "indent-decrease", "indent-increase", "list-unordered",
               "paper-airplane", "paper-airplane-filled", "redo", "reply", "reply-all",
               "sidebar-collapse", "sidebar-expand", "sign-in", "undo"}
# Those of one set only, by how it draws them. Fluent's own list names those to
# mirror (directionType in its metadata), as Material's does (autoMirrored in
# its drawings for Android). The days in Fluent's calendar begin at one side, for
# which it has a second drawing. Material's label points along the line. Lucide
# has no list. Its page has lines of writing, the first of them short.
DIRECTIONAL_IN = {
    "fluent": {"calendar", "calendar-filled", "folder-open-filled", "nav-calendar", "sync"},
    "lucide": {"file-text-filled"},
    "material": {"book", "contrast", "copy", "draft-filled", "file", "file-added", "file-filled",
                 "tag-filled"},
}
# A reflection would turn these numbers around, so each set has a drawing apart
# in its rtl folder.
DRAWN_APART = {"list-ordered"}
MACRO = re.compile(r"\bslint!\s*\{")
LOOK_ATTRIBUTE = '#[library_path(look) = "ui/looks/{}"]'
# A test that makes its window for several looks names each in a macro's call.
LOOK_BY_MACRO = "#[library_path(look) = $folder]"

ICON_FILE = re.compile(r'@image-url\("[^"]*icons/[a-z0-9-]+/(outline|filled|rtl)/([^/"]+)\.svg"\)')
IMPORT = re.compile(r'^import\s*\{([^}]*)\}\s*from\s*"([^"]+)"\s*;[ \t]*\n', re.M)
LOOK_IMPORT = re.compile(r'from\s*"(?:@look\b|[^"]*\blooks/)[^"]*"')
SLINT_SCROLLS = re.compile(r'^import\s*\{[^}]*\b(?:ScrollView|ListView)\b[^}]*\}\s*from\s*"std-widgets\.slint"')
COMMENT = re.compile(r"//.*")
SCRIM = re.compile(r"\bAppTheme\.scrim\b")
KEEPS_SIDES = UI / "components" / "left-to-right.slint"
SIDES_MARK = re.compile(r"\bcache[-_]rendering[-_]hint\s*(?:<=>|:(?!\s*true\b))")
TAKES_POINTER = re.compile(r"\b(TouchArea|InputShield)\s*\{")
DIALOG = re.compile(r"(?:([a-z-]+)\s*:=\s*)?\bDialogSurface\s*\{")
# The cards that aren't a form's: the form's own, a question's, one whose Tab
# moves between its answers, and two that show progress, the last of them in the
# app's window.
PLAIN_DIALOGS = {UI / "components" / "form-surface.slint", UI / "components" / "confirmation-dialog.slint",
                 UI / "dialogs" / "rendering-info-dialog.slint", UI / "dialogs" / "store-damage-dialog.slint"}
PLAIN_CARDS = {(UI / "app.slint", "startup-card")}
# The test that opens every form names each. A form's title may be one of
# several, or come from what uses it, which can't be told here.
FORM = re.compile(r"\bFormSurface\s*\{.*?^\s*name:([^;]*);", re.M | re.S)
FORM_TITLE = re.compile(r'@tr\("([^"{]*)')
FORMS_TEST = ROOT / "tests" / "form_keyboard.rs"
FILL_RED = re.compile(r"(?<![\w-])(?:text-)?color\s*:[^;{}]*\bAppTheme\.destructive(?![\w-])")
BEHAVIOR = re.compile(r"\b(TouchArea|InputShield|FocusScope|FocusVisibleScope|SwipeGestureHandler|TextInput)\b"
                      r"|\baccessible-(?!role:\s*none\b)[a-z-]+\s*(?::|=>)")
COMPONENT = re.compile(r"^export (?:component|global) ([A-Za-z0-9_]+)[^\n]*\{\n(.*?)^\}", re.M | re.S)
MEMBER = re.compile(r"^    (?:(in|out|in-out) property <([^>]+)> ([a-z0-9-]+)"
                    r"|(?:pure )?(callback) ([a-z0-9-]+)"
                    r"|public (?:pure )?(function) ([a-z0-9-]+))", re.M)


def sources():
    files = sorted(UI.rglob("*.slint")) + sorted((ROOT / "docs" / "design-system").glob("*.slint"))
    return [path for path in files if not any(part.startswith(".") for part in path.relative_to(ROOT).parts)]


def name(path):
    return path.relative_to(ROOT).as_posix()


def roles():
    """The icons the app names: the two families of the default look's set, and
    the destinations of a phone's navigation (NAV_GLYPHS)."""
    found = []
    for family, suffix in FAMILIES.items():
        for icon in sorted((LUCIDE / family).glob("*.svg")):
            if not re.fullmatch(r"[a-z][a-z0-9-]*", icon.stem):
                raise SystemExit(f"{name(icon)}: an icon's name is lowercase letters, digits and dashes")
            found.append((icon.stem + suffix, family, icon.name))
    for role, stem in NAV_GLYPHS.items():
        if not (LUCIDE / "filled" / f"{stem}.svg").exists():
            raise SystemExit(f"{role}: {name(LUCIDE / 'filled' / (stem + '.svg'))} isn't there")
        found.append((role, "filled", f"{stem}.svg"))
    names = [role for role, _, _ in found]
    twice = sorted({role for role in names if names.count(role) > 1})
    if twice:
        raise SystemExit("Two icons would share the role " + ", ".join(twice))
    return sorted(found)


def reflected(source):
    """A drawing the other way around, with the lines above it that say where it is from."""
    drawing = source.read_text(encoding="utf-8")
    start = drawing.index(">", drawing.index("<svg")) + 1
    end = drawing.rindex("</svg>")
    left, _, width, _ = map(float, re.search(r'viewBox="([^"]+)"', drawing[:start])[1].split())
    return (f"<!-- {name(source)} reflected by scripts/check-looks.py. -->\n{drawing[:start]}"
            f'<g transform="translate({2 * left + width:g} 0) scale(-1 1)">{drawing[start:end]}</g>{drawing[end:]}')


def check_reflections(icon_set, fix):
    """Each reflection in a set's rtl folder is of the drawing as it is now."""
    folder, problems, wanted = UI / "icons" / icon_set / "rtl", [], {}
    for role, family, file in roles():
        if role in DRAWN_APART:
            wanted[file] = None
        elif role in DIRECTIONAL | DIRECTIONAL_IN.get(icon_set, set()):
            for drawn in FAMILIES if family == "filled" else [family]:
                source = UI / "icons" / icon_set / drawn / file
                if source.exists():
                    wanted[f"{source.stem}{FAMILIES[drawn]}.svg"] = reflected(source)
    for file, drawing in sorted(wanted.items()):
        path = folder / file
        if drawing is None:
            if not path.exists():
                problems.append(f"{name(path)} is missing: this icon's drawing from right to left.")
        elif not path.exists() or path.read_text(encoding="utf-8") != drawing:
            if fix:
                folder.mkdir(exist_ok=True)
                path.write_text(drawing, encoding="utf-8")
                print(f"wrote {name(path)}")
            else:
                problems.append(f"{name(path)} isn't the reflection of its drawing. "
                                "Run scripts/check-looks.py --fix.")
    problems += [f"{name(path)}: no icon shows it." for path in sorted(folder.glob("*.svg"))
                 if path.name not in wanted]
    return problems


def look_icons(look):
    """A look's icons.slint, from its icon set, and the drawings the set lacks.

    Another look's set draws each role under the default set's file name. Where
    it has no filled drawing, the role shows its outline, as a design that
    keeps one weight does. A look in ONE_WEIGHT shows the outline wherever its
    set has one."""
    icon_set = ICON_SETS[look.name]
    stays_filled = ONE_WEIGHT.get(look.name)
    way = "in" if look.name in SYSTEM_SYMBOLS else "out"
    lines, missing = [], []
    for role, family, file in roles():
        if look != DEFAULT and family == "filled":
            outlined = (stays_filled is not None and role not in NAV_GLYPHS
                        and pathlib.Path(file).stem not in stays_filled
                        and (UI / "icons" / icon_set / "outline" / file).exists())
            if outlined or not (UI / "icons" / icon_set / family / file).exists():
                family = "outline"
        if not (UI / "icons" / icon_set / family / file).exists():
            missing.append(f"ui/icons/{icon_set}/{family}/{file}")
        drawing = f'@image-url("../../icons/{icon_set}/{family}/{file}")'
        if role in DIRECTIONAL | DIRECTIONAL_IN.get(icon_set, set()) | DRAWN_APART:
            turned = f"{pathlib.Path(file).stem}{FAMILIES[family]}.svg"
            drawing = (f'UiDirection.right-to-left\n        ? @image-url("../../icons/{icon_set}/rtl/{turned}")\n'
                       f"        : {drawing}")
        lines.append(f"    {way} property <image> {role}: {drawing};\n")
    if look == DEFAULT:
        head = ("// The default look's icons by role: Lucide's outlines, and the filled family\n"
                "// made from them as `-filled` (docs/design-system.md, Looks). The list comes\n"
                "// from ui/icons/lucide; scripts/check-looks.py --fix writes it. A `nav-` role\n"
                "// is a destination as the navigation at the bottom of a phone shows it, the\n"
                "// filled drawing in every look.\n")
    elif stays_filled is not None:
        kept = ", ".join(sorted(stays_filled))
        head = (f"// This look's icons by role, from ui/icons/{icon_set} (docs/design-system.md,\n"
                "// Looks), in one weight: a filled role shows its outline where the set has\n"
                "// one. Being filled is how these say something is on, so they stay filled:\n"
                f"// {kept}.\n"
                "// The `nav-` roles stay filled too: they are the destinations in the\n"
                "// navigation at the bottom of a phone, and a tab bar's glyphs are filled.\n"
                "// scripts/check-looks.py --fix writes the list.\n")
    else:
        head = (f"// This look's icons by role, from ui/icons/{icon_set} (docs/design-system.md,\n"
                "// Looks). A role without a filled drawing there shows its outline. A `nav-`\n"
                "// role is a destination as the navigation at the bottom of a phone shows it.\n"
                "// scripts/check-looks.py --fix writes the list.\n")
    if look.name in SYSTEM_SYMBOLS:
        head += ("// Each is an input: where the app runs on the system this look is made for,\n"
                 f"// the Rust code sets it to the system's own symbol ({SYMBOL_TABLE}).\n")
    head += 'import { UiDirection } from "../../direction.slint";\n\n'
    return head + "export global Icons {\n" + "".join(lines) + "}\n", missing


def system_symbols(look):
    """A look's table of system symbols, as each role's names, best first, and what is wrong with it."""
    path = look / SYMBOL_TABLE
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        return {}, [f"{name(path)} can't be read: {error}"]
    found, problems = {}, []
    for number, line in enumerate(lines, 1):
        if not line or line.startswith("#"):
            continue
        role, *cells = line.split("\t")
        symbols = [SYMBOL.fullmatch(cell) for cell in cells]
        if not symbols or not all(symbols):
            problems.append(f"{name(path)}:{number}: a line is an icon's role, then its symbols, each as "
                            "`name release`, with a tab before each.")
            continue
        if role in found:
            problems.append(f"{name(path)}:{number}: {role} is listed twice.")
        releases = [(int(symbol.group(2)), int(symbol.group(3) or 0)) for symbol in symbols]
        if releases[-1] > OLDEST_SYMBOLS:
            problems.append(f"{name(path)}:{number}: {symbols[-1].group(1)} is newer than the oldest systems "
                            "the app runs on. Add an older symbol after it.")
        if any(later >= earlier for earlier, later in zip(releases, releases[1:])):
            problems.append(f"{name(path)}:{number}: a symbol that follows another must be older than it.")
        if role in DIRECTIONAL and any(SYMBOL_SIDES & set(symbol.group(1).split(".")) for symbol in symbols):
            problems.append(f"{name(path)}:{number}: {role} has a direction, and this symbol keeps its side from "
                            "right to left. Take the one named by direction, such as chevron.backward.")
        found[role] = [symbol.group(1) for symbol in symbols]
    wanted = [role for role, _, _ in roles()]
    problems += [f"{name(path)}: no symbol for {role}." for role in wanted if role not in found]
    problems += [f"{name(path)}: {role} isn't an icon of the app." for role in found if role not in wanted]
    return found, problems


def symbols_rust(look, table):
    """The Rust that sets a look's icons to the system's symbols, from its table."""
    lines = [f"// Written by scripts/check-looks.py --fix from {name(look / SYMBOL_TABLE)}.\n\n"
             "use crate::Icons;\n"
             "use slint::Image;\n\n"
             "/// Set each icon to the system's symbol for it. `symbol` gives the image of\n"
             "/// the newest of the names it's given that this system has.\n"
             "pub(super) fn set(icons: &Icons<'_>, symbol: impl Fn(&'static [&'static str]) -> Image) {\n"]
    for role, _, _ in roles():
        names = ", ".join(f'"{symbol}"' for symbol in table[role])
        lines.append(f"    icons.set_{role.replace('-', '_')}(symbol(&[{names}]));\n")
    return "".join(lines) + "}\n"


def check_sources(look):
    """A set taken from elsewhere says where each drawing is from, in its sources.json."""
    icon_set = UI / "icons" / ICON_SETS[look.name]
    listed = icon_set / "sources.json"
    if ICON_SETS[look.name] == ICON_SETS[DEFAULT.name] or not listed.exists():
        return []
    known = set(json.loads(listed.read_text(encoding="utf-8"))["icons"])
    drawn = {f"{family}/{icon.name}" for family in FAMILIES for icon in (icon_set / family).glob("*.svg")}
    drawn |= {f"rtl/{file}" for role, _, file in roles() if role in DRAWN_APART}
    return ([f"{name(listed)} doesn't say where {file} is from." for file in sorted(drawn - known)]
            + [f"{name(listed)} lists {file}, which isn't there." for file in sorted(known - drawn)])


def icons_import(path):
    """Where `path` imports Icons from: its own look, or the app's look."""
    if LOOKS in path.parents:
        return "icons.slint"
    return pathlib.PurePosixPath(os.path.relpath(ENTRY, path.parent)).as_posix()


def with_roles(path, text):
    """`text` with each icon named by file turned into its role, and the import it needs."""
    replaced = ICON_FILE.sub(lambda found: "Icons." + found.group(2) + FAMILIES.get(found.group(1), ""), text)
    if replaced == text:
        return text
    source = icons_import(path)
    for found in IMPORT.finditer(replaced):
        if found.group(2) == source:
            names = {part.strip() for part in found.group(1).split(",") if part.strip()} | {"Icons"}
            line = "import { " + ", ".join(sorted(names)) + ' } from "' + source + '";\n'
            return replaced[:found.start()] + line + replaced[found.end():]
    line = 'import { Icons } from "' + source + '";\n'
    imports = list(re.finditer(r"^import\b[^;]*;[ \t]*\n", replaced, re.M))
    at = imports[-1].end() if imports else 0
    return replaced[:at] + line + replaced[at:]


def members(path):
    """What each exported component of a look's file offers its control."""
    found = {}
    for component in COMPONENT.finditer(path.read_text(encoding="utf-8")):
        offers = set()
        for member in MEMBER.finditer(component.group(2)):
            if member.group(1):
                offers.add(f"{member.group(1)} property <{member.group(2)}> {member.group(3)}")
            else:
                offers.add(f"{member.group(4) or member.group(6)} {member.group(5) or member.group(7)}")
        found[component.group(1)] = offers
    return found


def check_looks():
    problems = []
    wanted = {path.name: members(path) for path in sorted(DEFAULT.glob("*.slint"))}
    for look in sorted(path for path in LOOKS.iterdir() if path.is_dir()):
        for path in sorted(look.glob("*.slint")):
            if path.name == "icons.slint":
                continue
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if BEHAVIOR.search(line):
                    problems.append(f"{name(path)}:{number}: a face only draws. The pointer, the keyboard "
                                    "and the accessibility tree belong to its control.")
        if look == DEFAULT:
            continue
        for file, components in wanted.items():
            path = look / file
            if not path.exists():
                problems.append(f"{name(look)}: no {file}, which the default look has.")
                continue
            has = members(path)
            if file == "icons.slint" and look.name in SYSTEM_SYMBOLS:
                # Its icons are inputs, which the Rust code sets (see SYSTEM_SYMBOLS).
                has = {component: {member.replace("in property <image>", "out property <image>", 1)
                                   for member in offers}
                       for component, offers in has.items()}
            for component, offers in components.items():
                if component not in has:
                    problems.append(f"{name(path)}: no {component}, which the default look has.")
                    continue
                for member in sorted(offers - has[component]):
                    problems.append(f"{name(path)}: {component} lacks `{member}`, which the default look has.")
                for member in sorted(has[component] - offers):
                    problems.append(f"{name(path)}: {component} has `{member}`, which the default look doesn't.")
    return problems


def check_macros():
    """A `slint!` macro reads no project file, so one that draws the app's UI names the look."""
    problems = []
    for path in sorted((ROOT / "tests").glob("*.rs")) + sorted((ROOT / "src").rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for found in MACRO.finditer(text):
            depth, end = 1, found.end()
            while depth and end < len(text):
                depth += {"{": 1, "}": -1}.get(text[end], 0)
                end += 1
            body = text[found.end():end]
            if re.search(r'from\s*"\.\./(?:ui|docs)/', body) and not any(
                    LOOK_ATTRIBUTE.format(look) in body for look in ICON_SETS) and LOOK_BY_MACRO not in body:
                line = text.count("\n", 0, found.start()) + 1
                problems.append(f"{name(path)}:{line}: this `slint!` draws the app's UI without naming the "
                                f"look. Add `{LOOK_ATTRIBUTE.format(DEFAULT.name)}` under its edition.")
    return problems


def check_project():
    """slint-project.json tells the build, the tools and editors which look is the default one."""
    wanted = DEFAULT.relative_to(ROOT).as_posix()
    try:
        project = json.loads((ROOT / "slint-project.json").read_text(encoding="utf-8"))
        named = project.get("library-paths", {}).get("look")
    except (OSError, ValueError) as error:
        return [f"slint-project.json can't be read: {error}"]
    if named != wanted:
        return [f'slint-project.json names {named!r} as the `look` library. The default look is "{wanted}".']
    return []


def main():
    fix = sys.argv[1:] == ["--fix"]
    if sys.argv[1:] and not fix:
        print(__doc__, file=sys.stderr)
        return 2
    problems = []
    for look in sorted(path for path in LOOKS.iterdir() if path.is_dir()):
        if look.name not in ICON_SETS:
            problems.append(f"{name(look)}: scripts/check-looks.py doesn't name this look's icon set.")
            continue
        icons = look / "icons.slint"
        expected, missing = look_icons(look)
        problems += [f"{file} is missing: the look {look.name} has no drawing for this role." for file in missing]
        problems += check_sources(look)
        if not icons.exists() or icons.read_text(encoding="utf-8") != expected:
            if fix:
                icons.write_text(expected, encoding="utf-8")
                print(f"wrote {name(icons)}")
            else:
                problems.append(f"{name(icons)} doesn't list the icons in ui/icons/{ICON_SETS[look.name]}. "
                                "Run scripts/check-looks.py --fix.")
        if look.name in SYSTEM_SYMBOLS:
            table, wrong = system_symbols(look)
            problems += wrong
            rust = SYSTEM_SYMBOLS[look.name]
            if wrong:
                continue
            expected = symbols_rust(look, table)
            if not rust.exists() or rust.read_text(encoding="utf-8") != expected:
                if fix:
                    rust.parent.mkdir(parents=True, exist_ok=True)
                    rust.write_text(expected, encoding="utf-8")
                    print(f"wrote {name(rust)}")
                else:
                    problems.append(f"{name(rust)} doesn't set the symbols in {name(look / SYMBOL_TABLE)}. "
                                    "Run scripts/check-looks.py --fix.")
    known = {role for role, _, _ in roles()}
    problems += [f"scripts/check-looks.py: {role} has a direction and isn't an icon of the app."
                 for role in sorted(DIRECTIONAL.union(DRAWN_APART, *DIRECTIONAL_IN.values()) - known)]
    for icon_set in sorted(set(ICON_SETS.values())):
        problems += check_reflections(icon_set, fix)
    changed = 0
    forms_test = FORMS_TEST.read_text(encoding="utf-8")
    for path in sources():
        if path.name == "icons.slint" and LOOKS in path.parents:
            continue
        text = path.read_text(encoding="utf-8")
        if fix:
            replaced = with_roles(path, text)
            if replaced != text:
                path.write_text(replaced, encoding="utf-8")
                changed += 1
                text = replaced
        for number, line in enumerate(text.splitlines(), 1):
            for found in ICON_FILE.finditer(line):
                problems.append(f"{name(path)}:{number}: names an icon's file. Use "
                                f"Icons.{found.group(2)}{FAMILIES.get(found.group(1), '')} instead, or run "
                                "scripts/check-looks.py --fix (docs/design-system.md, Looks).")
            if LOOKS not in path.parents and path not in HANDS_ON and LOOK_IMPORT.search(line):
                problems.append(f"{name(path)}:{number}: imports from a look. Import its faces and icons "
                                "from ui/look.slint, its parts from ui/look-parts.slint, its values "
                                "from ui/design-system.slint and ui/typography.slint, and its font "
                                "from ui/typeface.slint.")
            if path != KEEPS_SIDES and SIDES_MARK.search(COMMENT.sub("", line)):
                problems.append(f"{name(path)}:{number}: keeps its sides by Slint's property. Use a part of "
                                f"{name(KEEPS_SIDES)} (docs/design-system.md, Right to left).")
            if not path.is_relative_to(UI) or LOOKS in path.parents:
                continue
            if SLINT_SCROLLS.search(line):
                problems.append(f"{name(path)}:{number}: imports Slint's own scroll view, whose bars are the "
                                "same in every look. Import ScrollView and ListView from ui/scroll-view.slint.")
            if FILL_RED.search(line):
                problems.append(f"{name(path)}:{number}: gives a text the red of a fill. "
                                "Take AppTheme.destructive-text.")
        if not path.is_relative_to(UI) or LOOKS in path.parents:
            continue
        code = COMMENT.sub("", text)
        for card in () if path in PLAIN_DIALOGS else DIALOG.finditer(code):
            if (path, card.group(1)) in PLAIN_CARDS:
                continue
            number = code.count("\n", 0, card.start()) + 1
            problems.append(f"{name(path)}:{number}: puts a form on a DialogSurface, where the keyboard stays "
                            "behind it. Use a FormSurface (docs/design-system.md, Dialogs).")
        for form in FORM.finditer(code):
            titles = FORM_TITLE.findall(form.group(1))
            if titles and not any(f'"{title}' in forms_test for title in titles):
                number = code.count("\n", 0, form.start()) + 1
                problems.append(f"{name(path)}:{number}: no form in {name(FORMS_TEST)} is called {titles[0]!r}. "
                                "Add it to FORMS there.")
        scrims = [scrim.start() for scrim in SCRIM.finditer(code)]
        for start, end in zip(scrims, scrims[1:] + [len(code)]):
            over = TAKES_POINTER.search(code, start, end)
            if not over or over.group(1) != "InputShield":
                number = code.count("\n", 0, start) + 1
                problems.append(f"{name(path)}:{number}: dims what is behind a dialog, where the wheel still "
                                "scrolls. Lay an InputShield over it (docs/design-system.md, Dialogs).")
    if fix:
        print(f"{changed} files now name their icons by role")
    problems += check_looks()
    problems += check_macros()
    problems += check_project()
    for problem in problems:
        print(problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
