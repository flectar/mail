#!/usr/bin/env python3
"""Shows what a change to the UI's components costs each of their uses.

Slint turns ui/app.slint into one Rust file, with a struct for every component
and a field in it for every property and item the component keeps. Moving a
control's drawing into a face (docs/design-system.md, Looks) should leave that
file the same but for names. This compares the file from before a change with
the one from after: how many structs, properties and bindings there are, which
structs gained or lost a field, and which components set up more bindings.

    slint-compiler -f rust --style fluent --no-default-translation-context \\
        -o before.rs .
    # make the change, write after.rs the same way
    python3 scripts/compare-generated-ui.py before.rs after.rs

It ends with 1 when a struct or a component's bindings differ.
"""
import collections
import re
import sys

COUNTED = {
    "structs": "pub struct ",
    "properties": "sp :: Property <",
    "bindings": "set_property_binding",
    "animated bindings": "set_animated_property_binding",
    "two-way bindings": "link_two_way",
    "conditionals": "sp :: Conditional <",
    "repeaters": "sp :: Repeater <",
    "callbacks": "sp :: Callback <",
    "change trackers": "sp :: ChangeTracker",
}
NUMBERED = re.compile(r"_\d+")


def body_end(text, start):
    depth = 1
    while depth and start < len(text):
        depth += {"{": 1, "}": -1}.get(text[start], 0)
        start += 1
    return start - 1


def load(path):
    # The generator wraps lines anywhere, so everything is read as one line.
    text = " ".join(open(path, encoding="utf-8").read().split())
    structs = collections.defaultdict(list)
    for found in re.finditer(r"pub struct ([A-Za-z0-9_]+) \{", text):
        fields = collections.Counter()
        body = text[found.end():body_end(text, found.end())].replace(" ", "")
        for field in re.split(r"pub\(super\)|pub(?=[a-zA-Z_#])", body):
            if ":" in field:
                fields[NUMBERED.sub("_N", field.rstrip(",").split(":", 1)[1])] += 1
        structs[NUMBERED.sub("_N", found.group(1))].append(fields)
    bindings = collections.defaultdict(list)
    modules = [(found.start(), found.group(1)) for found in re.finditer(r"\bmod (sc_[A-Za-z0-9_]+) \{", text)]
    for (start, module), (end, _) in zip(modules, modules[1:] + [(len(text), None)]):
        body = text[start:end]
        bindings[NUMBERED.sub("_N", module)].append(
            (body.count("set_property_binding"), body.count("set_animated_property_binding"),
             body.count("link_two_way")))
    return {name: text.count(token) for name, token in COUNTED.items()}, structs, bindings


def main():
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    (old_counts, old_structs, old_bindings), (new_counts, new_structs, new_bindings) = map(load, sys.argv[1:])
    for name in COUNTED:
        change = "" if old_counts[name] == new_counts[name] else f" -> {new_counts[name]}"
        print(f"{name}: {old_counts[name]}{change}")
    differing = 0
    for name in sorted(set(old_structs) | set(new_structs)):
        as_keys = lambda group: collections.Counter(tuple(sorted(fields.items())) for fields in group)
        old, new = as_keys(old_structs.get(name, [])), as_keys(new_structs.get(name, []))
        if old == new:
            continue
        differing += 1
        gone, added = list((old - new).elements()), list((new - old).elements())
        detail = ""
        if len(gone) == 1 and len(added) == 1:
            before, after = collections.Counter(dict(gone[0])), collections.Counter(dict(added[0]))
            detail = "".join(f" +{kind}" for kind in (after - before).elements())
            detail += "".join(f" -{kind}" for kind in (before - after).elements())
        fields = lambda group: sum(count for struct in group for _, count in struct)
        print(f"struct {name}: {len(old_structs.get(name, []))} -> {len(new_structs.get(name, []))}, "
              f"fields {fields(gone)} -> {fields(added)}{detail.replace('sp::', '')}")
    for name in sorted(set(old_bindings) | set(new_bindings)):
        old, new = sorted(old_bindings.get(name, [])), sorted(new_bindings.get(name, []))
        if old != new:
            differing += 1
            print(f"component {name[3:]}: bindings, animated and two-way {old} -> {new}")
    print("Nothing a component keeps differs." if not differing else f"{differing} differ.")
    return 1 if differing else 0


if __name__ == "__main__":
    sys.exit(main())
