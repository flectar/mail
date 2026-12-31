#!/usr/bin/env python3
"""Reproduce windows-zones.tsv from the Unicode CLDR release named below."""
import pathlib
import urllib.request
import xml.etree.ElementTree as ET

VERSION = "49.1"
SOURCE = (
    "https://raw.githubusercontent.com/unicode-org/cldr/"
    f"release-{VERSION.replace('.', '-')}/common/supplemental/windowsZones.xml"
)


def generate(xml):
    zones, representatives = {}, {}
    for row in ET.fromstring(xml).findall(".//mapZone"):
        windows = row.attrib["other"]
        zones.setdefault(windows, set()).update(row.attrib["type"].split())
        if row.attrib["territory"] == "001":
            representatives[windows] = row.attrib["type"]
    return "".join(
        f"{windows}\t{representatives[windows]} "
        f"{' '.join(sorted(zones[windows] - {representatives[windows]}))}".rstrip() + "\n"
        for windows in sorted(zones)
    )


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="compare instead of overwriting")
    parser.add_argument("--source", type=pathlib.Path, help="use a previously downloaded windowsZones.xml")
    args = parser.parse_args()
    xml = args.source.read_bytes() if args.source else urllib.request.urlopen(SOURCE).read()
    output = pathlib.Path(__file__).with_name("windows-zones.tsv")
    generated = generate(xml)
    if args.check:
        assert output.read_text() == generated, "windows-zones.tsv differs from CLDR"
    else:
        output.write_text(generated)
