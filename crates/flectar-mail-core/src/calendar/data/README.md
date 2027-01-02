# Calendar timezone data

`windows-zones.tsv` is derived from `common/supplemental/windowsZones.xml` of
**Unicode CLDR** (the complete `mapZone` table, all territories), in the
release that `VERSION` in `generate_windows_zones.py` names.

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

`zone-names.txt` has the time zones an event can be given, one name a line,
sorted. They are the third column of `zone.tab` in the IANA time zone database,
release 2026f, which names one zone for each place and no old names. The
database is in the public domain. Make it again with

```sh
grep -v '^#' zone.tab | cut -f3 | LC_ALL=C sort -u > zone-names.txt
```
