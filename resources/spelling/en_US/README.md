# American English spelling dictionary

The Hunspell dictionary that OpenHarmony builds bundle, since that system has
no spell checker for apps. The files are unmodified copies from LibreOffice's
dictionaries.

- Dictionary: en_US Hunspell dictionary 2020.12.07, made from SCOWL by Kevin
  Atkinson, with LibreOffice's change of 2024-02-01 to the affix file. That
  change adds the typographic apostrophe to `WORDCHARS`, a setting `spellbook`
  doesn't read.
- Upstream: <https://github.com/LibreOffice/dictionaries/tree/208a9fd80b2a182fe20f224cd615119c6323ae2e/en>
- Commit: `208a9fd80b2a182fe20f224cd615119c6323ae2e`, the newest that changes
  `en/en_US.aff`, `en/en_US.dic` or `en/README_en_US.txt`.
- License: the terms and notices in `en/README_en_US.txt` from the same
  commit, which every package includes as
  [`LICENSES/en_US-dictionary-SCOWL.txt`](../../../LICENSES/en_US-dictionary-SCOWL.txt).

The test `platform::bundled_spelling::tests::bundled_files_match_the_hashes_their_readmes_pin`
checks these files against their SHA-256, given here with their paths from
the repository root:

| File | SHA-256 |
| --- | --- |
| `resources/spelling/en_US/en_US.aff` | `e746c882dd6f303c2c46e7452804b9201115a6942cfeb15f18f8edf774d2e24e` |
| `resources/spelling/en_US/en_US.dic` | `f0b1a234bd178bdd01875b2a392a9647f888b8fe879f79c52aae62c2759b3647` |
| `LICENSES/en_US-dictionary-SCOWL.txt` | `168b4c01cb841f766a72f310b065c04d09cff46376c37a81d799593ce751c371` |

To update the dictionary, take the newest commit of
<https://github.com/LibreOffice/dictionaries> that changes one of those three
upstream files. Copy `en_US.aff` and `en_US.dic` here and `README_en_US.txt`
to `LICENSES/en_US-dictionary-SCOWL.txt`, all unmodified, then update this
file and the dictionary's row in `THIRD_PARTY_NOTICES.md`.
