# Calendar timezone data

`windows-zones.tsv` is derived from **Unicode CLDR 48** (the complete
`mapZone` table, all territories), pinned to:

https://raw.githubusercontent.com/unicode-org/cldr/release-48/common/supplemental/windowsZones.xml

Each row contains a Windows identifier, a tab, and its space-separated IANA
identifiers. The territory `001` representative comes first; remaining names
are deduplicated and sorted. No network access is needed at runtime.
Jiff's bundled tzdb resolves additional IANA aliases.

Reproduce or check with Python's standard library:

```sh
python3 crates/flectar-mail-core/src/calendar/data/generate_windows_zones.py --check
# Optional offline input: --source /path/to/windowsZones.xml
```

The derived CLDR data is covered by the accompanying `UNICODE-LICENSE.txt`
(Unicode License v3). The generator and Rust code use the project's license.
VTIMEZONE definitions are generated at runtime from the bundled Jiff tzdb,
whose future rules are predictions, as with any tzdb-based calendar.
