use serde_json::{Value, json};

use super::*;

fn vcard(lines: &[&str]) -> String {
    let mut out = String::from("BEGIN:VCARD\r\nVERSION:4.0\r\n");
    for line in lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("END:VCARD\r\n");
    out
}

/// The card `from_vcard` gives for a vCard 4.0 with these lines, without
/// its `@type` and version.
fn import(lines: &[&str]) -> Value {
    let mut card = from_vcard(&vcard(lines)).unwrap();
    assert_eq!(card.remove("@type"), Some(json!("Card")));
    assert_eq!(card.remove("version"), Some(json!("2.0")));
    Value::Object(card)
}

fn card(value: &Value) -> &Card {
    value.as_object().unwrap()
}

/// The vCard for a card, after checking that reading it back gives the
/// card again.
fn round_trip(value: &Value) -> String {
    let vcard = to_vcard(card(value)).unwrap();
    let back = from_vcard(&vcard).unwrap();
    assert_eq!(normalize(&back), normalize(card(value)), "vCard:\n{vcard}");
    vcard
}

/// The unfolded lines of a vCard between VERSION and END.
fn lines(vcard: &str) -> Vec<String> {
    let unfolded = vcard.replace("\r\n ", "");
    let lines: Vec<String> = unfolded.split("\r\n").map(str::to_owned).collect();
    assert_eq!(lines[0], "BEGIN:VCARD");
    assert_eq!(lines[1], "VERSION:4.0");
    assert_eq!(lines[lines.len() - 2], "END:VCARD");
    assert_eq!(lines[lines.len() - 1], "");
    lines[2..lines.len() - 2].to_vec()
}

fn jsprops(vcard: &str) -> Vec<String> {
    lines(vcard)
        .into_iter()
        .filter(|line| line.starts_with("JSPROP"))
        .collect()
}

// RFC 9555 section 2, one test per figure.

#[test]
fn figure_1_and_2_group_names() {
    // A group that ties a property only to an unknown one is kept on both.
    assert_eq!(
        import(&["item1.TEL;VALUE=uri:tel:+1-555-555-5555", "item1.X-FOO:bar"]),
        json!({
            "phones": {
                "PHONE-1": {
                    "number": "tel:+1-555-555-5555",
                    "vCardParams": { "group": "item1" }
                }
            },
            "vCardProps": [["x-foo", { "group": "item1" }, "unknown", "bar"]]
        })
    );
    // A group of one property says nothing.
    assert_eq!(
        import(&["item2.TEL;VALUE=uri:tel:+1-555-555-5555"]),
        json!({ "phones": { "PHONE-1": { "number": "tel:+1-555-555-5555" } } })
    );
}

#[test]
fn figure_3_one_dominant_language() {
    assert_eq!(
        import(&[
            "FN;LANGUAGE=EN:John Doe",
            "TITLE;ALTID=1;LANGUAGE=EN:Boss",
            "TITLE;ALTID=1;LANGUAGE=fr:Patron",
        ]),
        json!({
            "language": "en",
            "name": { "full": "John Doe" },
            "titles": { "TITLE-1": { "kind": "title", "name": "Boss" } },
            "localizations": { "fr": { "titles/TITLE-1/name": "Patron" } }
        })
    );
}

#[test]
fn figure_4_property_without_language() {
    assert_eq!(
        import(&[
            "FN:John Doe",
            "TITLE;ALTID=1:Boss",
            "TITLE;ALTID=1;LANGUAGE=fr:Patron",
        ]),
        json!({
            "name": { "full": "John Doe" },
            "titles": { "TITLE-1": { "kind": "title", "name": "Boss" } },
            "localizations": { "fr": { "titles/TITLE-1/name": "Patron" } }
        })
    );
}

#[test]
fn figure_5_phonetic() {
    assert_eq!(
        import(&[
            "LANGUAGE:zh-Hant",
            "N;ALTID=1;LANGUAGE=zh-Hant:孫;中山;文,逸仙;;",
            "N;ALTID=1;PHONETIC=jyut;SCRIPT=Latn;LANGUAGE=yue:syun1;zung1saan1;man4,jat6sin1;;",
        ]),
        json!({
            "language": "zh-Hant",
            "name": {
                "components": [
                    { "kind": "surname", "value": "孫" },
                    { "kind": "given", "value": "中山" },
                    { "kind": "given2", "value": "文" },
                    { "kind": "given2", "value": "逸仙" }
                ]
            },
            "localizations": {
                "yue": {
                    "name/phoneticSystem": "jyut",
                    "name/phoneticScript": "Latn",
                    "name/components/0/phonetic": "syun1",
                    "name/components/1/phonetic": "zung1saan1",
                    "name/components/2/phonetic": "man4",
                    "name/components/3/phonetic": "jat6sin1"
                }
            }
        })
    );
}

#[test]
fn phonetic_in_the_card_language_sets_the_components() {
    assert_eq!(
        import(&[
            "N;ALTID=1:山田;太郎;;;",
            "N;ALTID=1;PHONETIC=script;SCRIPT=Hrkt:やまだ;たろう;;;",
        ]),
        json!({
            "name": {
                "components": [
                    { "kind": "surname", "value": "山田", "phonetic": "やまだ" },
                    { "kind": "given", "value": "太郎", "phonetic": "たろう" }
                ],
                "phoneticScript": "Hrkt"
            }
        })
    );
}

#[test]
fn figure_6_and_21_tel_and_prop_id() {
    assert_eq!(
        import(&[
            "TEL;PROP-ID=PHONE-A;VALUE=uri;PREF=1;TYPE=\"voice,home\":tel:+1-555-555-5555;ext=5555",
            "TEL;PROP-ID=PHONE-B;VALUE=uri;TYPE=home:tel:+33-01-23-45-67",
        ]),
        json!({
            "phones": {
                "PHONE-A": {
                    "contexts": { "private": true },
                    "features": { "voice": true },
                    "number": "tel:+1-555-555-5555;ext=5555",
                    "pref": 1
                },
                "PHONE-B": {
                    "contexts": { "private": true },
                    "number": "tel:+33-01-23-45-67"
                }
            }
        })
    );
    assert_eq!(
        import(&[
            "TEL;VALUE=uri;PREF=1;TYPE=\"voice,home\":tel:+1-555-555-5555;ext=5555",
            "TEL;VALUE=uri;TYPE=home:tel:+33-01-23-45-67",
        ])["phones"],
        json!({
            "PHONE-1": {
                "contexts": { "private": true },
                "features": { "voice": true },
                "number": "tel:+1-555-555-5555;ext=5555",
                "pref": 1
            },
            "PHONE-2": {
                "contexts": { "private": true },
                "number": "tel:+33-01-23-45-67"
            }
        })
    );
}

#[test]
fn figure_7_and_8_kind_and_source() {
    assert_eq!(
        import(&[
            "KIND:individual",
            "SOURCE:https://dir.example.com/addrbook/jdoe/Jean%20Dupont.vcf",
        ]),
        json!({
            "kind": "individual",
            "directories": {
                "ENTRY-1": {
                    "kind": "entry",
                    "uri": "https://dir.example.com/addrbook/jdoe/Jean%20Dupont.vcf"
                }
            }
        })
    );
}

#[test]
fn figure_9_anniversaries() {
    // The figure's death date reads `"year": 15` for the day.
    assert_eq!(
        import(&[
            "BDAY:19531015T231000Z",
            "BIRTHPLACE:123 Main Street\\nAny Town, CA 91921-1234\\nU.S.A.",
            "DEATHDATE:19960415",
            "DEATHPLACE:5 Court Street\\nNew England, ND 58647\\nU.S.A.",
            "ANNIVERSARY:19860201",
        ]),
        json!({
            "anniversaries": {
                "ANNIVERSARY-1": {
                    "kind": "birth",
                    "date": { "@type": "Timestamp", "utc": "1953-10-15T23:10:00Z" },
                    "place": { "full": "123 Main Street\nAny Town, CA 91921-1234\nU.S.A." }
                },
                "ANNIVERSARY-2": {
                    "kind": "death",
                    "date": { "year": 1996, "month": 4, "day": 15 },
                    "place": { "full": "5 Court Street\nNew England, ND 58647\nU.S.A." }
                },
                "ANNIVERSARY-3": {
                    "kind": "wedding",
                    "date": { "year": 1986, "month": 2, "day": 1 }
                }
            }
        })
    );
}

#[test]
fn figure_10_to_14_identification() {
    assert_eq!(
        import(&[
            "FN:John Q. Public\\, Esq.",
            "GRAMGENDER:NEUTER",
            "PRONOUNS;PREF=2:they/them",
            "PRONOUNS;PREF=1:xe/xir",
            "N;SORT-AS=\"Stevenson,John Philip\":Stevenson;John;Philip,Paul;Dr.;Jr.,M.D.,A.C.P.;;Jr.",
            "NICKNAME:Johnny",
            "PHOTO:https://www.example.com/pub/photos/jqpublic.gif",
        ]),
        json!({
            "name": {
                "full": "John Q. Public, Esq.",
                "components": [
                    { "kind": "surname", "value": "Stevenson" },
                    { "kind": "given", "value": "John" },
                    { "kind": "given2", "value": "Philip" },
                    { "kind": "given2", "value": "Paul" },
                    { "kind": "title", "value": "Dr." },
                    { "kind": "credential", "value": "M.D." },
                    { "kind": "credential", "value": "A.C.P." },
                    { "kind": "generation", "value": "Jr." }
                ],
                "sortAs": { "surname": "Stevenson", "given": "John Philip" }
            },
            "speakToAs": {
                "grammaticalGender": "neuter",
                "pronouns": {
                    "PRONOUNS-1": { "pronouns": "they/them", "pref": 2 },
                    "PRONOUNS-2": { "pronouns": "xe/xir", "pref": 1 }
                }
            },
            "nicknames": { "NICK-1": { "name": "Johnny" } },
            "media": {
                "PHOTO-1": {
                    "kind": "photo",
                    "uri": "https://www.example.com/pub/photos/jqpublic.gif"
                }
            }
        })
    );
}

#[test]
fn figure_15_adr() {
    assert_eq!(
        import(&["ADR;TYPE=work;CC=US:;;54321 Oak St;Reston;VA;20190;USA;;;;54321;Oak St;;;;;;"]),
        json!({
            "addresses": {
                "ADDR-1": {
                    "contexts": { "work": true },
                    "components": [
                        { "kind": "number", "value": "54321" },
                        { "kind": "name", "value": "Oak St" },
                        { "kind": "locality", "value": "Reston" },
                        { "kind": "region", "value": "VA" },
                        { "kind": "postcode", "value": "20190" },
                        { "kind": "country", "value": "USA" }
                    ],
                    "countryCode": "US"
                }
            }
        })
    );
}

#[test]
fn figure_16_to_20_communications() {
    assert_eq!(
        import(&[
            "EMAIL;TYPE=work:jqpublic@xyz.example.com",
            "EMAIL;PREF=1:jane_doe@example.com",
            "IMPP;PREF=1:xmpp:alice@example.com",
            "LANG;TYPE=work;PREF=1:en",
            "LANG;TYPE=work;PREF=2:fr",
            "LANG;TYPE=home:fr",
            "LANGUAGE:de-AT",
            "SOCIALPROFILE;SERVICE-TYPE=Mastodon:https://example.com/@foo",
        ]),
        json!({
            "emails": {
                "EMAIL-1": { "contexts": { "work": true }, "address": "jqpublic@xyz.example.com" },
                "EMAIL-2": { "address": "jane_doe@example.com", "pref": 1 }
            },
            "onlineServices": {
                "OS-1": { "uri": "xmpp:alice@example.com", "pref": 1, "vCardName": "impp" },
                "OS-2": { "service": "Mastodon", "uri": "https://example.com/@foo" }
            },
            "preferredLanguages": {
                "LANG-1": { "language": "en", "contexts": { "work": true }, "pref": 1 },
                "LANG-2": { "language": "fr", "contexts": { "work": true }, "pref": 2 },
                "LANG-3": { "language": "fr", "contexts": { "private": true } }
            },
            "language": "de-AT"
        })
    );
}

#[test]
fn map_entries_go_out_most_preferred_first() {
    // A JSContact map has no order but `pref` (RFC 9553 sections 1.4.1 and
    // 1.5.3), so the vCard lists the preferred number first, whatever keys
    // the server gave, such as Cyrus's hashes.
    let vcard = round_trip(&json!({
        "phones": {
            "0cbd": { "number": "+1 555 0101" },
            "f642": { "number": "+1 555 0100", "pref": 1 },
            "a7e0": { "number": "+1 555 0102", "pref": 2 }
        }
    }));
    let numbers = lines(&vcard)
        .into_iter()
        .filter(|line| line.starts_with("TEL"))
        .map(|line| line.rsplit(':').next().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(numbers, ["+1 555 0100", "+1 555 0102", "+1 555 0101"]);
}

#[test]
fn figure_22_to_27_organizational() {
    assert_eq!(
        import(&[
            "CONTACT-URI;PREF=1:mailto:contact@example.com",
            "LOGO:https://www.example.com/pub/logos/abccorp.jpg",
            "ORG;SORT-AS=\"ABC\":ABC\\, Inc.;North American Division;Marketing",
            "RELATED;TYPE=friend:urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            "RELATED;TYPE=contact:https://example.com/directory/john.vcf",
            "RELATED;VALUE=text:Please contact my deputy John for any inquiries.",
            "TITLE:Research Scientist",
            "group1.ROLE:Project Leader",
            "group1.ORG:ABC\\, Inc.",
        ]),
        json!({
            "links": {
                "CONTACT-1": { "kind": "contact", "uri": "mailto:contact@example.com", "pref": 1 }
            },
            "media": {
                "LOGO-1": { "kind": "logo", "uri": "https://www.example.com/pub/logos/abccorp.jpg" }
            },
            "organizations": {
                "ORG-1": {
                    "name": "ABC, Inc.",
                    "units": [{ "name": "North American Division" }, { "name": "Marketing" }],
                    "sortAs": "ABC"
                },
                "ORG-2": { "name": "ABC, Inc." }
            },
            "relatedTo": {
                "urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6": { "relation": { "friend": true } },
                "https://example.com/directory/john.vcf": { "relation": { "contact": true } },
                "Please contact my deputy John for any inquiries.": { "relation": {} }
            },
            "titles": {
                "TITLE-1": { "kind": "title", "name": "Research Scientist" },
                "TITLE-2": { "kind": "role", "name": "Project Leader", "organizationId": "ORG-2" }
            }
        })
    );
    assert_eq!(
        import(&[
            "KIND:group",
            "FN:The Doe family",
            "MEMBER:urn:uuid:03a0e51f-d1aa-4385-8a53-e29025acd8af",
            "MEMBER;PREF=1:urn:uuid:b8767877-b4a1-4c70-9acc-505d3819e519",
        ]),
        json!({
            "kind": "group",
            "name": { "full": "The Doe family" },
            "members": {
                "urn:uuid:03a0e51f-d1aa-4385-8a53-e29025acd8af": true,
                "urn:uuid:b8767877-b4a1-4c70-9acc-505d3819e519": true
            }
        })
    );
}

#[test]
fn figure_28_to_31_personal_information() {
    assert_eq!(
        import(&[
            "EXPERTISE;LEVEL=beginner;INDEX=2:Chinese literature",
            "EXPERTISE;INDEX=1;LEVEL=expert:chemistry",
            "HOBBY;INDEX=1;LEVEL=high:reading",
            "INTEREST;INDEX=2;LEVEL=MEDIUM:r&b music",
            "ORG-DIRECTORY;INDEX=1:https://directory.mycompany.example.com",
            "ORG-DIRECTORY;PREF=1:ldap://ldap.tech.example/o=Tech,ou=Engineering",
        ]),
        json!({
            "personalInfo": {
                "PERSINFO-1": { "kind": "expertise", "value": "Chinese literature", "level": "low", "listAs": 2 },
                "PERSINFO-2": { "kind": "expertise", "value": "chemistry", "level": "high", "listAs": 1 },
                "PERSINFO-3": { "kind": "hobby", "value": "reading", "level": "high", "listAs": 1 },
                "PERSINFO-4": { "kind": "interest", "value": "r&b music", "level": "medium", "listAs": 2 }
            },
            "directories": {
                "DIRECTORY-1": { "kind": "directory", "uri": "https://directory.mycompany.example.com", "listAs": 1 },
                "DIRECTORY-2": { "kind": "directory", "uri": "ldap://ldap.tech.example/o=Tech,ou=Engineering", "pref": 1 }
            }
        })
    );
}

#[test]
fn figure_32_to_39_explanatory() {
    assert_eq!(
        import(&[
            "CATEGORIES:internet,IETF,Industry,Information Technology",
            "CLIENTPIDMAP:1;urn:uuid:3df403f4-5924-4bb7-b077-3c711d9eb34b",
            "CREATED:19940930T143510Z",
            "NOTE;CREATED=20221123T150132Z;AUTHOR-NAME=\"John\":Office hours are from 0800 to 1715 EST\\, Mon-Fri.",
            "PRODID:ACME Contacts App version 1.23.5",
            "REV:19951031T222710Z",
            "SOUND:CID:JOHNQPUBLIC.19960229T080000.xyzMail@example.com",
            "UID:urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            "URL:https://example.org/restaurant.french/~chezchic.html",
        ]),
        json!({
            "keywords": {
                "internet": true,
                "IETF": true,
                "Industry": true,
                "Information Technology": true
            },
            "vCardProps": [[
                "clientpidmap", {}, "unknown", "1;urn:uuid:3df403f4-5924-4bb7-b077-3c711d9eb34b"
            ]],
            "created": "1994-09-30T14:35:10Z",
            "notes": {
                "NOTE-1": {
                    "note": "Office hours are from 0800 to 1715 EST, Mon-Fri.",
                    "created": "2022-11-23T15:01:32Z",
                    "author": { "name": "John" }
                }
            },
            "prodId": "ACME Contacts App version 1.23.5",
            "updated": "1995-10-31T22:27:10Z",
            "media": {
                "SOUND-1": {
                    "kind": "sound",
                    "uri": "CID:JOHNQPUBLIC.19960229T080000.xyzMail@example.com"
                }
            },
            "uid": "urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            "links": {
                "LINK-1": { "uri": "https://example.org/restaurant.french/~chezchic.html" }
            }
        })
    );
}

#[test]
fn figure_40_x_ablabel() {
    assert_eq!(
        import(&[
            "item1.TEL;VALUE=uri:tel:+1-555-555-5555",
            "item1.X-ABLabel:foo"
        ]),
        json!({
            "phones": { "PHONE-1": { "number": "tel:+1-555-555-5555", "label": "foo" } }
        })
    );
    // Without exactly one property to label, the label stays a vCard
    // property and the group stays on both.
    assert_eq!(
        import(&[
            "item1.TEL:+1 555",
            "item1.EMAIL:a@example.com",
            "item1.X-ABLabel:foo",
        ]),
        json!({
            "phones": { "PHONE-1": { "number": "+1 555", "vCardParams": { "group": "item1" } } },
            "emails": { "EMAIL-1": { "address": "a@example.com", "vCardParams": { "group": "item1" } } },
            "vCardProps": [["x-ablabel", { "group": "item1" }, "unknown", "foo"]]
        })
    );
}

#[test]
fn figure_41_to_44_security_and_calendars() {
    assert_eq!(
        import(&[
            "KEY:https://www.example.com/keys/jdoe.cer",
            "CALADRURI;PREF=1:mailto:janedoe@example.com",
            "CALADRURI:https://example.com/calendar/jdoe",
            "CALURI;PREF=1:https://cal.example.com/calA",
            "CALURI;MEDIATYPE=text/calendar:https://ftp.example.com/calA.ics",
            "FBURL;PREF=1:https://www.example.com/busy/janedoe",
            "FBURL;MEDIATYPE=text/calendar:https://example.com/busy/project-a.ifb",
        ]),
        json!({
            "cryptoKeys": { "KEY-1": { "uri": "https://www.example.com/keys/jdoe.cer" } },
            "schedulingAddresses": {
                "SCHEDULING-1": { "uri": "mailto:janedoe@example.com", "pref": 1 },
                "SCHEDULING-2": { "uri": "https://example.com/calendar/jdoe" }
            },
            "calendars": {
                "CAL-1": { "kind": "calendar", "uri": "https://cal.example.com/calA", "pref": 1 },
                "CAL-2": { "kind": "calendar", "uri": "https://ftp.example.com/calA.ics", "mediaType": "text/calendar" },
                "FBURL-1": { "kind": "freeBusy", "uri": "https://www.example.com/busy/janedoe", "pref": 1 },
                "FBURL-2": { "kind": "freeBusy", "uri": "https://example.com/busy/project-a.ifb", "mediaType": "text/calendar" }
            }
        })
    );
}

#[test]
fn figure_45_to_47_vcard_props_params_and_name() {
    assert_eq!(
        import(&[
            "item1.X-FOO;X-BAR=Hello:World!",
            "EMAIL;X-FOO=Bar:jane_doe@example.com",
        ]),
        json!({
            "vCardProps": [["x-foo", { "x-bar": "Hello", "group": "item1" }, "unknown", "World!"]],
            "emails": {
                "EMAIL-1": { "address": "jane_doe@example.com", "vCardParams": { "x-foo": "Bar" } }
            }
        })
    );
}

#[test]
fn figure_48_to_50_jsprop_reads_back() {
    assert_eq!(
        import(&[
            "JSPROP;JSPTR=\"someUnknownProperty\":true",
            "JSPROP;JSPTR=\"example.com:foo\":{\"bar\":1234}",
            "TEL;PROP-ID=phone1:tel:+33-01-23-45-67",
            "JSPROP;JSPTR=\"phones/phone1/example.com:foo~1bar\":\"tux hux\"",
        ]),
        json!({
            "someUnknownProperty": true,
            "example.com:foo": { "bar": 1234 },
            "phones": {
                "phone1": { "number": "tel:+33-01-23-45-67", "example.com:foo/bar": "tux hux" }
            }
        })
    );
}

#[test]
fn figure_48_to_50_jsprop_written() {
    let vcard = round_trip(&json!({
        "@type": "Card",
        "version": "2.0",
        "someUnknownProperty": true,
        "example.com:foo": { "bar": 1234 },
        "phones": {
            "phone1": { "number": "tel:+33-01-23-45-67", "example.com:foo/bar": "tux hux" }
        }
    }));
    assert_eq!(
        jsprops(&vcard),
        [
            "JSPROP;JSPTR=\"example.com:foo\":{\"bar\":1234}",
            "JSPROP;JSPTR=\"phones/phone1/example.com:foo~1bar\":\"tux hux\"",
            "JSPROP;JSPTR=\"someUnknownProperty\":true",
        ]
    );
    assert!(lines(&vcard).contains(&"TEL;PROP-ID=phone1;VALUE=uri:tel:+33-01-23-45-67".to_owned()));
}

#[test]
fn figure_51_to_53_jscomps_read() {
    assert_eq!(
        import(&[
            "N;JSCOMPS=\";1;0\":Doe;Jane;;;;;;",
            "FN;DERIVED=TRUE:Jane Doe"
        ]),
        json!({
            "name": {
                "components": [
                    { "kind": "given", "value": "Jane" },
                    { "kind": "surname", "value": "Doe" }
                ],
                "isOrdered": true
            }
        })
    );
    assert_eq!(
        import(&["N;JSCOMPS=\";1;2;2,1;0;6;4,1\":Stevenson;John;Philip,Paul;;Jr.,M.D.;;Jr."])["name"],
        json!({
            "components": [
                { "kind": "given", "value": "John" },
                { "kind": "given2", "value": "Philip" },
                { "kind": "given2", "value": "Paul" },
                { "kind": "surname", "value": "Stevenson" },
                { "kind": "generation", "value": "Jr." },
                { "kind": "credential", "value": "M.D." }
            ],
            "isOrdered": true
        })
    );
    // Figure 53 as erratum 8786 corrects it: the street number is
    // component 10 and the street name 11.
    assert_eq!(
        import(&[
            "ADR;JSCOMPS=\"s,\\, ;10;s, ;11;3\":;;54321 Oak St;Reston;;;;;;;54321;Oak St;;;;;;"
        ])["addresses"],
        json!({
            "ADDR-1": {
                "components": [
                    { "kind": "number", "value": "54321" },
                    { "kind": "separator", "value": " " },
                    { "kind": "name", "value": "Oak St" },
                    { "kind": "locality", "value": "Reston" }
                ],
                "defaultSeparator": ", ",
                "isOrdered": true
            }
        })
    );
}

#[test]
fn figure_51_to_53_jscomps_written() {
    let vcard = round_trip(&json!({
        "name": {
            "components": [
                { "kind": "given", "value": "Jane" },
                { "kind": "surname", "value": "Doe" }
            ],
            "isOrdered": true
        }
    }));
    assert_eq!(
        lines(&vcard),
        [
            "FN;DERIVED=TRUE:Jane Doe",
            "N;JSCOMPS=\";1;0\":Doe;Jane;;;;;"
        ]
    );
    let vcard = round_trip(&json!({
        "name": {
            "components": [
                { "kind": "given", "value": "John" },
                { "kind": "given2", "value": "Philip" },
                { "kind": "given2", "value": "Paul" },
                { "kind": "surname", "value": "Stevenson" },
                { "kind": "generation", "value": "Jr." },
                { "kind": "credential", "value": "M.D." }
            ],
            "isOrdered": true
        }
    }));
    assert_eq!(
        lines(&vcard)[1],
        "N;JSCOMPS=\";1;2;2,1;0;6;4,1\":Stevenson;John;Philip,Paul;;Jr.,M.D.;;Jr."
    );
    let vcard = round_trip(&json!({
        "addresses": {
            "a1": {
                "components": [
                    { "kind": "number", "value": "54321" },
                    { "kind": "separator", "value": " " },
                    { "kind": "name", "value": "Oak St" },
                    { "kind": "locality", "value": "Reston" }
                ],
                "defaultSeparator": ", ",
                "isOrdered": true
            }
        }
    }));
    assert!(lines(&vcard).contains(
        &"ADR;PROP-ID=a1;JSCOMPS=\"s,\\, ;10;s, ;11;3\":;;54321 Oak St;Reston;;;;;;;54321;Oak St;;;;;;"
            .to_owned()
    ));
    assert!(jsprops(&vcard).is_empty());
}

// Reading vCard data beyond the figures.

#[test]
fn reads_vcard_3() {
    let card = from_vcard(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         N:Doe;John;;Mr.;\r\n\
         FN:John Doe\r\n\
         ORG:Example Corp.\r\n\
         TITLE:Engineer\r\n\
         TEL;TYPE=WORK,VOICE:+1 555 0100\r\n\
         TEL;TYPE=CELL;TYPE=pref:+1 555 0101\r\n\
         EMAIL;TYPE=INTERNET,PREF:john@example.com\r\n\
         ADR;TYPE=HOME:;;123 Main St;Springfield;IL;62701;USA\r\n\
         PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQ\r\n\
         LOGO;VALUE=URL:http://example.com/logo.png\r\n\
         GEO:37.386013;-122.082932\r\n\
         TZ:-05:00\r\n\
         BDAY:1980-01-15\r\n\
         item1.URL:http://example.com\r\n\
         item1.X-ABLabel:_$!<HomePage>!$_\r\n\
         NOTE;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:Caf=C3=A9\r\n\
         CATEGORIES:Friends,Work\r\n\
         END:VCARD\r\n",
    )
    .unwrap();
    assert_eq!(
        Value::Object(card),
        json!({
            "@type": "Card",
            "version": "2.0",
            "name": {
                "full": "John Doe",
                "components": [
                    { "kind": "surname", "value": "Doe" },
                    { "kind": "given", "value": "John" },
                    { "kind": "title", "value": "Mr." }
                ]
            },
            "organizations": { "ORG-1": { "name": "Example Corp." } },
            "titles": { "TITLE-1": { "kind": "title", "name": "Engineer" } },
            "phones": {
                "PHONE-1": {
                    "number": "+1 555 0100",
                    "contexts": { "work": true },
                    "features": { "voice": true }
                },
                "PHONE-2": { "number": "+1 555 0101", "features": { "mobile": true }, "pref": 1 }
            },
            "emails": {
                "EMAIL-1": {
                    "address": "john@example.com",
                    "pref": 1,
                    "vCardParams": { "type": "INTERNET" }
                }
            },
            "addresses": {
                "ADDR-1": {
                    "components": [
                        { "kind": "name", "value": "123 Main St" },
                        { "kind": "locality", "value": "Springfield" },
                        { "kind": "region", "value": "IL" },
                        { "kind": "postcode", "value": "62701" },
                        { "kind": "country", "value": "USA" }
                    ],
                    "contexts": { "private": true },
                    "coordinates": "geo:37.386013,-122.082932",
                    "timeZone": "Etc/GMT+5"
                }
            },
            "media": {
                "PHOTO-1": { "kind": "photo", "uri": "data:image/jpeg;base64,/9j/4AAQ" },
                "LOGO-1": { "kind": "logo", "uri": "http://example.com/logo.png" }
            },
            "anniversaries": {
                "ANNIVERSARY-1": { "kind": "birth", "date": { "year": 1980, "month": 1, "day": 15 } }
            },
            "links": { "LINK-1": { "uri": "http://example.com", "label": "_$!<HomePage>!$_" } },
            "notes": { "NOTE-1": { "note": "Café" } },
            "keywords": { "Friends": true, "Work": true }
        })
    );
}

#[test]
fn a_bare_quoted_printable_parameter_still_decodes() {
    let card = from_vcard(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         FN:A\r\n\
         NOTE;QUOTED-PRINTABLE;CHARSET=UTF-8:Caf=C3=A9\r\n\
         END:VCARD\r\n",
    )
    .unwrap();
    assert_eq!(card["notes"], json!({ "NOTE-1": { "note": "Café" } }));
    assert!(!card.contains_key("vCardProps"), "{card:?}");
    assert_eq!(
        address_text("ADR;HOME;QUOTED-PRINTABLE;CHARSET=UTF-8:;;Stra=C3=9Fe 1;Berlin;;;"),
        "Straße 1, Berlin"
    );
}

#[test]
fn generated_keys_avoid_prop_ids() {
    let card = import(&[
        "EMAIL:a@example.com",
        "EMAIL;PROP-ID=EMAIL-1:b@example.com",
        "EMAIL;PROP-ID=x:c@example.com",
        "EMAIL;PROP-ID=x:d@example.com",
        "EMAIL;PROP-ID=not/an/id:e@example.com",
    ]);
    assert_eq!(
        card["emails"],
        json!({
            "EMAIL-2": { "address": "a@example.com" },
            "EMAIL-1": { "address": "b@example.com" },
            "x": { "address": "c@example.com" },
            "EMAIL-3": { "address": "d@example.com" },
            "EMAIL-4": { "address": "e@example.com" }
        })
    );
}

#[test]
fn invalid_jsprop_patches_stay_vcard_properties() {
    for pointer in ["phones/nope/x", "name/components/0/value", "", "a"] {
        let jsprop = format!("JSPROP;JSPTR=\"{pointer}\":1");
        let card = import(&[
            "FN:Jane",
            "JSPROP;JSPTR=\"ok\":true",
            &jsprop,
            "JSPROP;JSPTR=\"a/b\":2",
        ]);
        assert_eq!(card.get("ok"), None, "{pointer}");
        assert_eq!(
            card["vCardProps"].as_array().map(Vec::len),
            Some(3),
            "{pointer}"
        );
    }
    let card = import(&["FN:Jane", "JSPROP;JSPTR=\"x\":{not json"]);
    assert_eq!(
        card["vCardProps"],
        json!([["jsprop", { "jsptr": "x" }, "unknown", "{not json"]])
    );
}

#[test]
fn geo_and_tz_join_the_address_of_their_group() {
    let card = import(&[
        "item1.ADR:;;1 Main St;Town;;;",
        "ADR:;;2 Side St;City;;;",
        "item1.GEO:geo:1,2",
        "item1.TZ:Europe/Berlin",
        "GEO:geo:3,4",
        "item2.TZ;VALUE=utc-offset:+0130",
    ]);
    assert_eq!(card["addresses"]["ADDR-1"]["coordinates"], "geo:1,2");
    assert_eq!(card["addresses"]["ADDR-1"]["timeZone"], "Europe/Berlin");
    assert_eq!(card["addresses"]["ADDR-2"]["coordinates"], "geo:3,4");
    // A half-hour offset has no Etc zone.
    assert_eq!(
        card["vCardProps"],
        json!([["tz", { "group": "item2" }, "utc-offset", "+01:30"]])
    );
    // Two ungrouped addresses: a GEO of its own.
    let card = import(&["ADR:;;1 Main St;;;;", "ADR:;;2 Side St;;;;", "GEO:geo:5,6"]);
    assert_eq!(
        card["addresses"]["ADDR-3"],
        json!({ "coordinates": "geo:5,6" })
    );
}

#[test]
fn backward_compatible_values_count_once() {
    // Stalwart and Cyrus fill the street and extended address next to
    // JSCOMPS; the RFC 9554 components still decide.
    let card = import(&["ADR;JSCOMPS=\";10;11;8;3\":;5;10 Main St;Town;;;;;5;;10;Main St;;;;;;"]);
    assert_eq!(
        card["addresses"]["ADDR-1"],
        json!({
            "components": [
                { "kind": "number", "value": "10" },
                { "kind": "name", "value": "Main St" },
                { "kind": "apartment", "value": "5" },
                { "kind": "locality", "value": "Town" }
            ],
            "isOrdered": true
        })
    );
    // JSCOMPS that misses a value is stale: the order is not known, and
    // the parameter is not kept.
    let card = import(&["N;JSCOMPS=\";1\":Doe;Jane;;;;;"]);
    assert_eq!(card["name"].get("isOrdered"), None);
    assert_eq!(card["name"].get("vCardParams"), None);
    let card = import(&["ADR;JSCOMPS=\";3\":;;1 Main St;Town;;;"]);
    assert_eq!(card["addresses"]["ADDR-1"].get("isOrdered"), None);
    assert_eq!(card["addresses"]["ADDR-1"].get("vCardParams"), None);
    // A surname equal to the secondary surname is kept.
    let card = import(&["N:García,García;Ana;;;;García;"]);
    assert_eq!(
        card["name"]["components"],
        json!([
            { "kind": "surname", "value": "García" },
            { "kind": "given", "value": "Ana" },
            { "kind": "surname2", "value": "García" }
        ])
    );
}

#[test]
fn unknown_components_and_values_stay_vcard_properties() {
    let card = import(&[
        "N:Doe;Jane;;;;;;Extra",
        "BDAY;VALUE=text:circa 1800",
        "KIND:x-robot",
        "EMAIL:",
        "REV:20200101T000000",
    ]);
    assert_eq!(card.get("name"), None);
    assert_eq!(card.get("kind"), None);
    assert_eq!(card["vCardProps"].as_array().map(Vec::len), Some(5));
}

#[test]
fn rejects_anything_but_one_card() {
    assert!(from_vcard("").is_err());
    assert!(from_vcard("BEGIN:VCARD\r\nFN:A\r\n").is_err());
    assert!(from_vcard(&format!("{}{}", vcard(&["FN:A"]), vcard(&["FN:B"]))).is_err());
    assert!(from_vcard("BEGIN:VCARD\r\nBEGIN:VCARD\r\nEND:VCARD\r\nEND:VCARD\r\n").is_err());
    assert!(to_vcard(card(&json!({ "@type": "Group" }))).is_err());
}

// Writing cards.

fn full_card() -> Value {
    json!({
        "@type": "Card",
        "version": "2.0",
        "uid": "urn:uuid:5a6b0f5e-0c3a-4e0c-9a1e-3c2e4f6a7b8c",
        "kind": "individual",
        "language": "en",
        "prodId": "Example 1.0",
        "created": "2022-01-02T03:04:05Z",
        "updated": "2023-06-07T08:09:10Z",
        "name": {
            "full": "Dr. Ana María García López",
            "components": [
                { "kind": "title", "value": "Dr." },
                { "kind": "given", "value": "Ana" },
                { "kind": "given2", "value": "María" },
                { "kind": "surname", "value": "García" },
                { "kind": "surname2", "value": "López" }
            ],
            "sortAs": { "surname": "Garcia" }
        },
        "nicknames": { "NICK-1": { "name": "Ani" } },
        "speakToAs": {
            "grammaticalGender": "feminine",
            "pronouns": { "PRONOUNS-1": { "pronouns": "she/her", "pref": 1 } }
        },
        "organizations": {
            "ORG-1": { "name": "Example, Inc.", "units": [{ "name": "Research" }], "sortAs": "Example" }
        },
        "titles": {
            "TITLE-1": { "name": "Scientist", "organizationId": "ORG-1" },
            "TITLE-2": { "kind": "role", "name": "Lead" }
        },
        "emails": {
            "EMAIL-1": { "address": "ana@example.com", "contexts": { "work": true }, "pref": 1, "label": "Office" }
        },
        "phones": {
            "PHONE-1": {
                "number": "tel:+1-555-0100",
                "features": { "mobile": true, "text": true },
                "contexts": { "private": true }
            },
            "PHONE-2": { "number": "+34 600 000 000" }
        },
        "onlineServices": {
            "OS-1": { "uri": "xmpp:ana@example.com", "vCardName": "impp", "service": "XMPP" },
            "OS-2": { "uri": "https://social.example/@ana", "service": "Mastodon", "user": "@ana" },
            "OS-3": { "user": "ana_g", "service": "Signal" }
        },
        "addresses": {
            "ADDR-1": {
                "components": [
                    { "kind": "number", "value": "12" },
                    { "kind": "name", "value": "Main St" },
                    { "kind": "apartment", "value": "4B" },
                    { "kind": "locality", "value": "Springfield" },
                    { "kind": "region", "value": "IL" },
                    { "kind": "postcode", "value": "62701" },
                    { "kind": "country", "value": "USA" }
                ],
                "countryCode": "US",
                "coordinates": "geo:39.78,-89.65",
                "timeZone": "America/Chicago",
                "full": "12 Main St, Apt 4B\nSpringfield IL 62701",
                "contexts": { "private": true, "billing": true },
                "pref": 1
            }
        },
        "links": {
            "LINK-1": { "uri": "https://example.com/ana", "label": "Blog" },
            "CONTACT-1": { "kind": "contact", "uri": "mailto:contact@example.com" }
        },
        "anniversaries": {
            "ANNIVERSARY-1": {
                "kind": "birth",
                "date": { "year": 1980, "month": 2, "day": 29 },
                "place": { "full": "Madrid" }
            },
            "ANNIVERSARY-2": {
                "kind": "wedding",
                "date": { "@type": "Timestamp", "utc": "2010-06-05T14:00:00Z" }
            },
            "ANNIVERSARY-3": { "kind": "death", "date": { "month": 7, "day": 4 } }
        },
        "media": {
            "PHOTO-1": { "kind": "photo", "uri": "data:image/png;base64,iVBORw0KGgo=", "mediaType": "image/png" }
        },
        "preferredLanguages": {
            "LANG-1": { "language": "es", "pref": 1 },
            "LANG-2": { "language": "en", "contexts": { "work": true } }
        },
        "calendars": {
            "CAL-1": { "kind": "calendar", "uri": "https://cal.example.com/ana" },
            "FBURL-1": { "kind": "freeBusy", "uri": "https://cal.example.com/ana/fb" }
        },
        "schedulingAddresses": { "SCHEDULING-1": { "uri": "mailto:ana@example.com", "label": "Invites" } },
        "cryptoKeys": { "KEY-1": { "uri": "https://example.com/ana.asc", "mediaType": "application/pgp-keys" } },
        "directories": {
            "DIRECTORY-1": { "kind": "directory", "uri": "ldap://ldap.example.com/o=Example", "listAs": 1 },
            "ENTRY-1": { "kind": "entry", "uri": "https://example.com/ana.vcf" }
        },
        "personalInfo": {
            "PERSINFO-1": { "kind": "expertise", "value": "chemistry", "level": "high", "listAs": 1 },
            "PERSINFO-2": { "kind": "hobby", "value": "chess", "level": "medium" },
            "PERSINFO-3": { "kind": "interest", "value": "jazz; blues" }
        },
        "notes": {
            "NOTE-1": {
                "note": "Met at the conference; likes tea, not coffee.\nCall after 10.",
                "created": "2022-11-23T15:01:32Z",
                "author": { "name": "John", "uri": "mailto:john@example.com" }
            }
        },
        "keywords": { "friends": true, "work, colleagues": true },
        "relatedTo": {
            "urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6": { "relation": { "friend": true, "colleague": true } },
            "Her deputy John": { "relation": {} }
        },
        "vCardProps": [["x-foo", { "x-bar": "Hello" }, "unknown", "World!"]]
    })
}

#[test]
fn writes_every_member_natively() {
    let vcard = round_trip(&full_card());
    assert!(jsprops(&vcard).is_empty(), "{vcard}");
    let lines = lines(&vcard);
    for expected in [
        "PRODID:Example 1.0",
        "UID:urn:uuid:5a6b0f5e-0c3a-4e0c-9a1e-3c2e4f6a7b8c",
        "KIND:individual",
        "LANGUAGE:en",
        "FN:Dr. Ana María García López",
        "N;SORT-AS=Garcia:García,López;Ana;María;Dr.;;López;",
        "GRAMGENDER:feminine",
        "PRONOUNS;PROP-ID=PRONOUNS-1;PREF=1:she/her",
        "NICKNAME;PROP-ID=NICK-1:Ani",
        "item1.ORG;PROP-ID=ORG-1;SORT-AS=Example:Example\\, Inc.;Research",
        "item1.TITLE;PROP-ID=TITLE-1:Scientist",
        "ROLE;PROP-ID=TITLE-2:Lead",
        "item2.EMAIL;PROP-ID=EMAIL-1;PREF=1;TYPE=work:ana@example.com",
        "item2.X-ABLabel:Office",
        "TEL;PROP-ID=PHONE-1;VALUE=uri;TYPE=home,cell,text:tel:+1-555-0100",
        "TEL;PROP-ID=PHONE-2:+34 600 000 000",
        "IMPP;PROP-ID=OS-1;SERVICE-TYPE=XMPP:xmpp:ana@example.com",
        "SOCIALPROFILE;PROP-ID=OS-2;USERNAME=@ana;SERVICE-TYPE=Mastodon:https://social.example/@ana",
        "SOCIALPROFILE;PROP-ID=OS-3;VALUE=text;SERVICE-TYPE=Signal:ana_g",
        "ADR;PROP-ID=ADDR-1;LABEL=\"12 Main St, Apt 4B^nSpringfield IL 62701\";GEO=\"geo:39.78,-89.65\";TZ=America/Chicago;CC=US;PREF=1;TYPE=billing,home:;4B;12 Main St;Springfield;IL;62701;USA;;4B;;12;Main St;;;;;;",
        "item3.URL;PROP-ID=LINK-1:https://example.com/ana",
        "item3.X-ABLabel:Blog",
        "CONTACT-URI;PROP-ID=CONTACT-1:mailto:contact@example.com",
        "BDAY;PROP-ID=ANNIVERSARY-1:19800229",
        "BIRTHPLACE:Madrid",
        "ANNIVERSARY;PROP-ID=ANNIVERSARY-2:20100605T140000Z",
        "DEATHDATE;PROP-ID=ANNIVERSARY-3:--0704",
        "PHOTO;PROP-ID=PHOTO-1;MEDIATYPE=image/png:data:image/png;base64,iVBORw0KGgo=",
        "LANG;PROP-ID=LANG-1;PREF=1:es",
        "LANG;PROP-ID=LANG-2;TYPE=work:en",
        "CALURI;PROP-ID=CAL-1:https://cal.example.com/ana",
        "FBURL;PROP-ID=FBURL-1:https://cal.example.com/ana/fb",
        "item4.CALADRURI;PROP-ID=SCHEDULING-1:mailto:ana@example.com",
        "item4.X-ABLabel:Invites",
        "KEY;PROP-ID=KEY-1;MEDIATYPE=application/pgp-keys:https://example.com/ana.asc",
        "ORG-DIRECTORY;PROP-ID=DIRECTORY-1;INDEX=1:ldap://ldap.example.com/o=Example",
        "SOURCE;PROP-ID=ENTRY-1:https://example.com/ana.vcf",
        "EXPERTISE;PROP-ID=PERSINFO-1;LEVEL=expert;INDEX=1:chemistry",
        "HOBBY;PROP-ID=PERSINFO-2;LEVEL=medium:chess",
        "INTEREST;PROP-ID=PERSINFO-3:jazz\\; blues",
        "NOTE;PROP-ID=NOTE-1;CREATED=20221123T150132Z;AUTHOR=\"mailto:john@example.com\";AUTHOR-NAME=John:Met at the conference\\; likes tea\\, not coffee.\\nCall after 10.",
        "CATEGORIES:friends,work\\, colleagues",
        "RELATED;VALUE=text:Her deputy John",
        "RELATED;TYPE=colleague,friend:urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
        "CREATED:20220102T030405Z",
        "REV:20230607T080910Z",
        "X-FOO;X-BAR=Hello:World!",
    ] {
        assert!(
            lines.contains(&expected.to_owned()),
            "missing {expected}\n{vcard}"
        );
    }
    assert_eq!(lines.len(), 47, "{vcard}");
}

#[test]
fn imported_cards_survive_a_round_trip() {
    let vcards = [
        vcard(&[
            "FN;LANGUAGE=EN:John Doe",
            "TITLE;ALTID=1;LANGUAGE=EN:Boss",
            "TITLE;ALTID=1;LANGUAGE=fr:Patron",
            "N;ALTID=2:Doe;John;;;;;",
            "N;ALTID=2;LANGUAGE=ja:ドウ;ジョン;;;;;",
            "N;ALTID=2;PHONETIC=ipa:doʊ;dʒɑn;;;;;",
        ]),
        vcard(&[
            "LANGUAGE:zh-Hant",
            "N;ALTID=1;LANGUAGE=zh-Hant:孫;中山;文,逸仙;;",
            "N;ALTID=1;PHONETIC=jyut;SCRIPT=Latn;LANGUAGE=yue:syun1;zung1saan1;man4,jat6sin1;;",
        ]),
        vcard(&[
            "FN:A",
            "item1.TEL:+1 555",
            "item1.EMAIL:a@example.com",
            "item1.X-ABLabel:foo",
            "item2.X-FOO:bar",
            "item2.ADR:;;1 Main St;;;;",
            "item2.GEO:geo:1,2",
            "GEO:geo:3,4",
            "JSPROP;JSPTR=\"example.com:x\":[1,2]",
            "CLIENTPIDMAP:1;urn:uuid:3df403f4-5924-4bb7-b077-3c711d9eb34b",
            "EMAIL;PID=1.1;X-A=\"b,c\";X-D=e,f:z@example.com",
            "BDAY;CALSCALE=gregorian:--0229",
            "BDAY:2000",
            "DEATHPLACE;VALUE=uri:geo:1,2",
        ]),
        vcard(&["FN:Lonely", "UID:no scheme\\, with a comma"]),
    ];
    for vcard in vcards {
        let card = from_vcard(&vcard).unwrap();
        let written = to_vcard(&card).unwrap();
        let back = from_vcard(&written).unwrap();
        assert_eq!(normalize(&back), normalize(&card), "{vcard}\n{written}");
    }
}

#[test]
fn server_shaped_cards_survive_a_round_trip() {
    // Stalwart: `vCard.properties` for what it could not convert, with
    // text unescaped.
    let stalwart = json!({
        "@type": "Card",
        "version": "2.0",
        "uid": "urn:uuid:0d3f8a2e-8b1b-4c4b-8f1a-0e2b3c4d5e6f",
        "name": {
            "@type": "Name",
            "full": "Jane Doe",
            "components": [
                { "@type": "NameComponent", "kind": "given", "value": "Jane" },
                { "@type": "NameComponent", "kind": "surname", "value": "Doe" }
            ],
            "isOrdered": true,
            "defaultSeparator": " "
        },
        "emails": { "k1": { "@type": "EmailAddress", "address": "jane@example.com" } },
        "vCard": {
            "properties": [
                ["x-abuid", {}, "unknown", "1234:ABPerson"],
                ["x-multi", { "group": "item9" }, "unknown", "line one\nline two"]
            ]
        }
    });
    let vcard = to_vcard(card(&stalwart)).unwrap();
    let mut expected = stalwart.clone();
    let properties = expected["vCard"]["properties"].take();
    expected.as_object_mut().unwrap().remove("vCard");
    expected["vCardProps"] = properties;
    assert_eq!(
        normalize(&from_vcard(&vcard).unwrap()),
        normalize(card(&expected)),
        "{vcard}"
    );
    assert!(
        lines(&vcard).contains(&"X-ABUID:1234:ABPerson".to_owned()),
        "{vcard}"
    );
    assert!(
        lines(&vcard).contains(&"item9.X-MULTI:line one\\nline two".to_owned()),
        "{vcard}"
    );
    // Cyrus: version 1.0, types everywhere, unordered components in its
    // own order, vendor members.
    let cyrus = json!({
        "@type": "Card",
        "version": "1.0",
        "uid": "4ae3c2a1-0b0c-4a6f-9d5e-2c1b0a9f8e7d",
        "name": {
            "@type": "Name",
            "components": [
                { "@type": "NameComponent", "kind": "credential", "value": "PhD" },
                { "@type": "NameComponent", "kind": "surname", "value": "Mustermann" },
                { "@type": "NameComponent", "kind": "given", "value": "Max" },
                { "@type": "NameComponent", "kind": "generation", "value": "Jr." }
            ],
            "isOrdered": false
        },
        "titles": { "t1": { "@type": "Title", "kind": "title", "name": "CEO" } },
        "addresses": {
            "a1": {
                "@type": "Address",
                "components": [
                    { "kind": "locality", "value": "Berlin" },
                    { "kind": "name", "value": "Unter den Linden" },
                    { "kind": "number", "value": "1" }
                ]
            }
        },
        "onlineServices": { "s1": { "uri": "https://example.com/@max", "vCardName": "socialprofile" } },
        "cyrusimap.org:importance": 1.5
    });
    let vcard = round_trip(&cyrus);
    assert_eq!(
        jsprops(&vcard),
        ["JSPROP;JSPTR=\"cyrusimap.org:importance\":1.5"],
        "{vcard}"
    );
    assert!(lines(&vcard).contains(&"FN;DERIVED=TRUE:Max Mustermann\\, Jr.\\, PhD".to_owned()));
    assert!(lines(&vcard).contains(&"N:Mustermann;Max;;;Jr.,PhD;;Jr.".to_owned()));
    assert!(lines(&vcard).contains(
        &"ADR;PROP-ID=a1:;;1 Unter den Linden;Berlin;;;;;;;1;Unter den Linden;;;;;;".to_owned()
    ));
}

#[test]
fn members_without_a_vcard_property_travel_in_jsprop() {
    let value = json!({
        "name": {
            "full": "Jane",
            "phoneticSystem": "ipa",
            "components": [{ "kind": "given", "value": "Jane", "phonetic": "dʒeɪn" }]
        },
        "anniversaries": {
            "a": { "kind": "birth", "date": { "year": 1990 } },
            "b": { "kind": "birth", "date": { "year": 1991 } },
            "c": { "kind": "example.com:graduation", "date": { "year": 2012 } },
            "d": { "kind": "wedding", "date": { "year": 2015 }, "place": { "full": "Rome" } }
        },
        "media": { "m": { "kind": "photo", "blobId": "Gb5f55i6" } },
        "emails": { "e": { "address": "jane@example.com", "contexts": { "example.com:x": true } } },
        "links": { "l": { "kind": "example.com:blog", "uri": "https://example.com" } },
        "titles": { "t": { "name": "Boss", "organizationId": "missing" } },
        "localizations": { "de": { "name/full": "Johanna" } },
        "relatedTo": { "x": { "relation": { "friend": true }, "example.com:since": 2001 } },
        "members": { "urn:uuid:1": true },
        "speakToAs": { "example.com:formal": true }
    });
    let vcard = round_trip(&value);
    assert!(
        lines(&vcard).contains(&"BDAY;PROP-ID=a:1990".to_owned()),
        "{vcard}"
    );
    assert!(
        lines(&vcard).contains(&"URL;PROP-ID=l:https://example.com".to_owned()),
        "{vcard}"
    );
    assert!(
        lines(&vcard).contains(&"MEMBER:urn:uuid:1".to_owned()),
        "{vcard}"
    );
}

#[test]
fn text_with_a_colon_stays_text() {
    let vcard = round_trip(&json!({
        "uid": "urn:uuid:0e8f",
        "phones": {
            "p1": { "number": "Desk: 555 0100" },
            "p2": { "number": "tel:+1-555-0101" }
        },
        "relatedTo": { "Jane Doe: sister": { "relation": { "sibling": true } } }
    }));
    let lines = lines(&vcard);
    for line in [
        "UID:urn:uuid:0e8f",
        "TEL;PROP-ID=p1:Desk: 555 0100",
        "TEL;PROP-ID=p2;VALUE=uri:tel:+1-555-0101",
        "RELATED;VALUE=text;TYPE=sibling:Jane Doe: sister",
    ] {
        assert!(lines.contains(&line.to_owned()), "{line} in\n{vcard}");
    }
}

#[test]
fn addresses_that_only_locate_become_geo_and_tz() {
    // The card's only address needs no group.
    let vcard = round_trip(&json!({
        "addresses": { "a": { "coordinates": "geo:1,2", "timeZone": "Europe/Berlin" } }
    }));
    let lines_written = lines(&vcard);
    assert!(
        lines_written.contains(&"GEO;PROP-ID=a:geo:1,2".to_owned()),
        "{vcard}"
    );
    assert!(
        lines_written.contains(&"TZ;PROP-ID=a:Europe/Berlin".to_owned()),
        "{vcard}"
    );
    assert!(!vcard.contains("ADR"), "{vcard}");
    // Next to other addresses, a group keeps each apart.
    let vcard = round_trip(&json!({
        "addresses": {
            "a": { "components": [{ "kind": "locality", "value": "Town" }] },
            "b": { "timeZone": "America/Chicago" },
            "c": { "coordinates": "geo:3,4", "vCardParams": { "group": "home" } }
        },
        "vCardProps": [["x-place", { "group": "home" }, "unknown", "cabin"]]
    }));
    assert!(jsprops(&vcard).is_empty(), "{vcard}");
    let lines_written = lines(&vcard);
    for line in [
        "ADR;PROP-ID=a:;;;Town;;;;;;;;;;;;;;",
        "item1.TZ;PROP-ID=b:America/Chicago",
        "home.GEO;PROP-ID=c:geo:3,4",
    ] {
        assert!(
            lines_written.contains(&line.to_owned()),
            "{line} in\n{vcard}"
        );
    }
}

#[test]
fn addresses_read_as_one_line_of_text() {
    // Written without the RFC 9554 components, as the app always read them.
    assert_eq!(
        address_text("ADR:;;12 St James Sq;London;;;UK"),
        "12 St James Sq, London, UK"
    );
    assert_eq!(
        address_text("item1.ADR;TYPE=home:;;a,b;Town;;;"),
        "a,b, Town"
    );
    // The RFC 9554 components rather than the street that repeats them,
    // however the repeated values are written.
    assert_eq!(
        address_text(
            "ADR;GEO=\"geo:12.3457,78.910\":;;123 Main Street;Any Town;CA;91921-1234;U.S.A;;;;123;Main Street;;;;;;"
        ),
        "123 Main Street, Any Town, CA, 91921-1234, U.S.A"
    );
    assert_eq!(
        address_text(
            "ADR:;Apt 4,Floor 2;123,Main Street;Town;;12345;;;Apt 4;Floor 2;123;Main Street;;;;;;"
        ),
        "Floor 2 Apt 4, 123 Main Street, Town, 12345"
    );
    // JSCOMPS orders the values and separates them. Where it names no
    // separator, values of one part of the address take a space and the
    // parts a comma.
    assert_eq!(
        address_text(
            "ADR;JSCOMPS=\";11;s, ;10;s,\\, ;5;s, ;3\":;;Hauptstraße 5;Berlin;;10115;;;;;5;Hauptstraße;;;;;;"
        ),
        "Hauptstraße 5, 10115 Berlin"
    );
    assert_eq!(
        address_text("ADR;JSCOMPS=\"s,\\, ;2;3\":;;1 Main St;Town;;;"),
        "1 Main St, Town"
    );
    assert_eq!(
        address_text("ADR;JSCOMPS=\";3;2\":;;Main St;Town;;;"),
        "Town, Main St"
    );
    // As Stalwart orders every address it stores.
    assert_eq!(
        address_text(
            "ADR;JSCOMPS=\";11;10;3;5;6\":;;Hauptstraße 5;Berlin;;10115;Germany;;;;5;Hauptstraße;;;;;;"
        ),
        "Hauptstraße 5, Berlin, 10115, Germany"
    );
    // One that does not fit the value says nothing.
    assert_eq!(
        address_text("ADR;JSCOMPS=\";3;2\":;;Main St;;;;"),
        "Main St"
    );
    // An address without values reads as its LABEL, else as nothing.
    assert_eq!(
        address_text("ADR;LABEL=\"1 Main St^nTown\":;;;;;;"),
        "1 Main St\nTown"
    );
    assert_eq!(address_text("ADR;GEO=\"geo:1,2\";CC=US:;;;;;;"), "");
    // The addresses this module writes read as their components.
    let vcard = round_trip(&json!({
        "addresses": {
            "a": {
                "components": [
                    { "kind": "name", "value": "Oak St" },
                    { "kind": "number", "value": "54321" },
                    { "kind": "locality", "value": "Reston" }
                ],
                "isOrdered": true,
                "defaultSeparator": ", ",
                "coordinates": "geo:38.96,-77.36"
            },
            "b": {
                "components": [
                    { "kind": "locality", "value": "Reston" },
                    { "kind": "number", "value": "54321" },
                    { "kind": "name", "value": "Oak St" }
                ]
            },
            "c": { "full": "54321 Oak St\nReston" }
        }
    }));
    let shown: Vec<String> = lines(&vcard)
        .iter()
        .filter(|line| line.starts_with("ADR"))
        .map(|line| address_text(line))
        .collect();
    assert_eq!(
        shown,
        [
            "Oak St, 54321, Reston",
            "54321 Oak St, Reston",
            "54321 Oak St\nReston"
        ],
        "{vcard}"
    );
}

#[test]
fn cards_without_a_name_get_an_empty_fn() {
    let vcard = round_trip(&json!({ "emails": { "e": { "address": "a@example.com" } } }));
    assert_eq!(lines(&vcard)[0], "FN:");
    let vcard = round_trip(&json!({ "name": { "full": "" } }));
    assert_eq!(lines(&vcard)[0], "FN:");
}

#[test]
fn generated_groups_skip_names_in_use() {
    let vcard = round_trip(&json!({
        "emails": {
            "e1": { "address": "a@example.com", "label": "One" },
            "e2": { "address": "b@example.com", "vCardParams": { "group": "item1" } },
            "e3": { "address": "c@example.com", "label": "Three", "vCardParams": { "group": "work" } }
        },
        "vCardProps": [["x-foo", { "group": "ITEM2" }, "unknown", "bar"]]
    }));
    let lines = lines(&vcard);
    assert!(
        lines.contains(&"item3.EMAIL;PROP-ID=e1:a@example.com".to_owned()),
        "{vcard}"
    );
    assert!(lines.contains(&"item3.X-ABLabel:One".to_owned()), "{vcard}");
    assert!(
        lines.contains(&"work.EMAIL;PROP-ID=e3:c@example.com".to_owned()),
        "{vcard}"
    );
    assert!(
        lines.contains(&"work.X-ABLabel:Three".to_owned()),
        "{vcard}"
    );
}

#[test]
fn long_values_fold_and_come_back() {
    let note = "ünïcödé ".repeat(40);
    let photo = format!("data:image/png;base64,{}", "A".repeat(3 * 1024 * 1024));
    let value = json!({
        "name": { "full": "Long" },
        "notes": { "n": { "note": note } },
        "media": { "p": { "kind": "photo", "uri": photo } }
    });
    let vcard = to_vcard(card(&value)).unwrap();
    for line in vcard.split("\r\n") {
        assert!(line.len() <= 75, "{line}");
    }
    // Larger than any vCard a server sends, but still this card.
    assert!(from_vcard(&vcard).is_err());
    let back = import::from_vcard_unlimited(&vcard).unwrap();
    assert_eq!(normalize(&back), normalize(card(&value)));
}

#[test]
fn patches_need_existing_parents_and_no_overlap() {
    let mut target = card(&json!({ "a": { "b": 1 }, "list": [{ "x": 1 }] })).clone();
    let path = |text: &str| patch::tokens(text);
    assert!(!patch::apply(
        &mut target,
        &[(path("a/b"), json!(2)), (path("a"), json!({}))]
    ));
    assert!(!patch::apply(&mut target, &[(path("missing/b"), json!(2))]));
    assert!(!patch::apply(&mut target, &[(path("list/0/x"), json!(2))]));
    assert_eq!(
        target,
        *card(&json!({ "a": { "b": 1 }, "list": [{ "x": 1 }] }))
    );
    assert!(patch::apply(
        &mut target,
        &[(path("/a/b"), Value::Null), (path("a/c~1d~0"), json!(3))]
    ));
    assert_eq!(
        target,
        *card(&json!({ "a": { "c/d~": 3 }, "list": [{ "x": 1 }] }))
    );
    assert_eq!(patch::pointer(&["a", "c/d~"]), "a/c~1d~0");
    // JSPTR may start with `/`, so an empty first token needs one.
    assert_eq!(patch::jsptr(&["", "x"]), "//x");
    assert_eq!(patch::tokens("//x"), ["", "x"]);
    assert_eq!(patch::jsptr(&[""]), "/");
    assert_eq!(patch::tokens("/"), [""]);
    assert!(patch::tokens("").is_empty());
}

#[test]
fn vcard_props_cannot_add_lines() {
    let value = json!({
        "name": { "full": "Jane" },
        "vCardProps": [
            ["x-link", {}, "uri", "https://example.com/a\r\nEMAIL:evil@example.com"],
            ["x-note", {}, "text", "one\ntwo"]
        ]
    });
    let vcard = round_trip(&value);
    assert!(
        !lines(&vcard).iter().any(|line| line.starts_with("EMAIL")),
        "{vcard}"
    );
    assert!(
        lines(&vcard).contains(&"X-NOTE;VALUE=TEXT:one\\ntwo".to_owned()),
        "{vcard}"
    );
}

#[test]
fn keys_a_pointer_cannot_name_are_patched_from_above() {
    let value = json!({
        "name": { "full": "Jane" },
        "keywords": { "tab\there": true, "bell\u{7}": true, "": true },
        "relatedTo": { "cr\rhere": { "relation": { "friend": true } } },
        "": { "empty": "key" }
    });
    let vcard = round_trip(&value);
    assert!(
        jsprops(&vcard).contains(&"JSPROP;JSPTR=\"/\":{\"empty\":\"key\"}".to_owned()),
        "{vcard}"
    );
    // A top-level name with a control character has no vCard form; the
    // rest of the card still comes back.
    let mut value = value;
    value["control\u{1}"] = json!(1);
    let vcard = to_vcard(card(&value)).unwrap();
    let mut back = from_vcard(&vcard).unwrap();
    assert_eq!(back.remove("control\u{1}"), None);
    value.as_object_mut().unwrap().remove("control\u{1}");
    assert_eq!(normalize(&back), normalize(card(&value)), "{vcard}");
}

#[test]
fn random_cards_come_back() {
    let strings = [
        "",
        " ",
        "x",
        "Doe",
        "a,b;c\\d",
        "line\nbreak",
        "cr\rhere",
        "é😀",
        "geo:1,2",
        "tel:+1-555",
        "Desk: 555",
        "https://example.com/a",
        "mailto:a@example.com",
        "urn:uuid:1",
        "data:image/png;base64,iVBORw0KGgo",
        "Europe/Berlin",
        "+0100",
        "2020-01-01T00:00:00Z",
        "2020-01-01T00:00:00.5Z",
        "\"quoted\"",
        "^caret",
        "tab\t",
    ];
    let keys = [
        "",
        "a",
        "k1",
        "K-2",
        "a/b",
        "~0",
        "é",
        "x\ny",
        "\u{1}",
        "example.com:x",
        "home",
    ];
    let fields = [
        "@type",
        "address",
        "number",
        "uri",
        "name",
        "full",
        "kind",
        "value",
        "contexts",
        "features",
        "pref",
        "label",
        "mediaType",
        "vCardParams",
        "vCardName",
        "service",
        "user",
        "date",
        "place",
        "coordinates",
        "timeZone",
        "countryCode",
        "components",
        "isOrdered",
        "defaultSeparator",
        "units",
        "sortAs",
        "organizationId",
        "note",
        "created",
        "author",
        "level",
        "listAs",
        "pronouns",
        "language",
        "relation",
        "phonetic",
        "phoneticSystem",
    ];
    let kinds = [
        "given",
        "surname",
        "surname2",
        "generation",
        "credential",
        "title",
        "given2",
        "separator",
        "name",
        "number",
        "apartment",
        "room",
        "locality",
        "country",
        "postcode",
        "district",
        "photo",
        "logo",
        "contact",
        "calendar",
        "freeBusy",
        "entry",
        "directory",
        "birth",
        "death",
        "wedding",
        "expertise",
        "hobby",
        "role",
        "x",
    ];
    let maps = [
        "emails",
        "phones",
        "addresses",
        "nicknames",
        "organizations",
        "titles",
        "links",
        "media",
        "onlineServices",
        "preferredLanguages",
        "anniversaries",
        "personalInfo",
        "notes",
        "cryptoKeys",
        "calendars",
        "schedulingAddresses",
        "directories",
    ];
    let mut random = generator(0x2545_F491_4F6C_DD1D);
    // A value for `field`, shaped as that member usually is.
    fn value(random: &mut impl FnMut(usize) -> usize, field: &str, pools: &Pools) -> Value {
        let text = |random: &mut dyn FnMut(usize) -> usize| {
            Value::from(pools.strings[random(pools.strings.len())])
        };
        match (field, random(8)) {
            (_, 0) => json!(random(3) as u64 * 50),
            (_, 1) => Value::Bool(random(2) == 0),
            ("components" | "units", _) => Value::Array(
                (0..random(4))
                    .map(|_| {
                        json!({
                            "kind": pools.kinds[random(pools.kinds.len())],
                            "value": text(random),
                            "name": text(random)
                        })
                    })
                    .collect(),
            ),
            ("contexts" | "features" | "relation" | "vCardParams" | "sortAs" | "author", _) => {
                Value::Object(
                    (0..random(3))
                        .map(|_| {
                            let key = pools.keys[random(pools.keys.len())].to_owned();
                            let value = if random(2) == 0 {
                                Value::Bool(true)
                            } else {
                                text(random)
                            };
                            (key, value)
                        })
                        .collect(),
                )
            }
            ("date", _) => match random(3) {
                0 => json!({ "year": 1990, "month": random(14) as u64, "day": random(32) as u64 }),
                1 => json!({ "@type": "Timestamp", "utc": text(random) }),
                _ => json!({ "month": 2, "day": 29 }),
            },
            ("place", _) => json!({ "full": text(random), "coordinates": text(random) }),
            ("kind", _) => Value::from(pools.kinds[random(pools.kinds.len())]),
            _ => text(random),
        }
    }
    struct Pools<'a> {
        strings: &'a [&'a str],
        keys: &'a [&'a str],
        kinds: &'a [&'a str],
    }
    let pools = Pools {
        strings: &strings,
        keys: &keys,
        kinds: &kinds,
    };
    for _ in 0..3000 {
        let mut card = Map::new();
        for _ in 0..random(6) {
            let member = maps[random(maps.len())];
            let entries: Map<String, Value> = (0..=random(2))
                .map(|_| {
                    let entry: Map<String, Value> = (0..=random(5))
                        .map(|_| {
                            let field = fields[random(fields.len())];
                            (field.to_owned(), value(&mut random, field, &pools))
                        })
                        .collect();
                    (keys[random(keys.len())].to_owned(), Value::Object(entry))
                })
                .collect();
            card.insert(member.to_owned(), Value::Object(entries));
        }
        for member in [
            "name",
            "speakToAs",
            "keywords",
            "members",
            "relatedTo",
            "uid",
            "kind",
        ] {
            if random(4) == 0 {
                let field = fields[random(fields.len())];
                let object: Map<String, Value> = (0..=random(4))
                    .map(|_| {
                        let field = fields[random(fields.len())];
                        (field.to_owned(), value(&mut random, field, &pools))
                    })
                    .collect();
                let member_value = match member {
                    "uid" | "kind" => value(&mut random, field, &pools),
                    "keywords" | "members" => {
                        json!({ keys[random(keys.len())]: true, strings[random(strings.len())]: true })
                    }
                    _ => Value::Object(object),
                };
                card.insert(member.to_owned(), member_value);
            }
        }
        let written = to_vcard(&card).unwrap();
        let back = from_vcard(&written).unwrap();
        assert_eq!(
            normalize(&back),
            normalize(&card),
            "{}\n{written}",
            Value::Object(card.clone())
        );
    }
}

#[test]
fn malformed_values_stay_vcard_properties() {
    let card = import(&[
        "BDAY;VALUE=date:--1é1",
        "TZ;VALUE=utc-offset:+0é0",
        "X-TIME;VALUE=time:12é",
        "REV:2020é1T000000Z",
    ]);
    assert_eq!(
        card["vCardProps"],
        json!([
            ["bday", {}, "date", "--1é1"],
            ["tz", {}, "utc-offset", "+0é0"],
            ["x-time", {}, "time", "12é"],
            ["rev", {}, "unknown", "2020é1T000000Z"]
        ])
    );
    round_trip(&card);
}

/// A fixed-seed xorshift generator: the same inputs on every run.
fn generator(mut state: u64) -> impl FnMut(usize) -> usize {
    move |bound| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound as u64) as usize
    }
}

#[test]
fn mangled_vcards_convert_without_panics_and_come_back() {
    let groups = ["", "", "", "item1.", "item2."];
    let names = [
        "FN",
        "N",
        "NICKNAME",
        "PHOTO",
        "BDAY",
        "ANNIVERSARY",
        "DEATHDATE",
        "BIRTHPLACE",
        "GENDER",
        "GRAMGENDER",
        "PRONOUNS",
        "ADR",
        "TEL",
        "EMAIL",
        "IMPP",
        "SOCIALPROFILE",
        "LANG",
        "LANGUAGE",
        "TZ",
        "GEO",
        "TITLE",
        "ROLE",
        "LOGO",
        "ORG",
        "MEMBER",
        "RELATED",
        "CATEGORIES",
        "NOTE",
        "PRODID",
        "REV",
        "UID",
        "URL",
        "KEY",
        "CALURI",
        "FBURL",
        "CALADRURI",
        "SOURCE",
        "KIND",
        "CREATED",
        "EXPERTISE",
        "HOBBY",
        "ORG-DIRECTORY",
        "CONTACT-URI",
        "JSPROP",
        "X-ABLabel",
        "X-FOO",
        "VERSION",
    ];
    let params = [
        "TYPE=home",
        "TYPE=work",
        "TYPE=cell",
        "TYPE=\"voice,home\"",
        "TYPE=pref",
        "PREF=1",
        "PREF=200",
        "ALTID=1",
        "ALTID=2",
        "LANGUAGE=fr",
        "LANGUAGE=de-AT",
        "PHONETIC=ipa",
        "SCRIPT=Latn",
        "JSCOMPS=\";1;0\"",
        "JSCOMPS=\"s,-;3;s,\\,;2\"",
        "JSCOMPS=\";0;s, ;2\"",
        "JSPTR=\"name/full\"",
        "JSPTR=\"example.com:x\"",
        "JSPTR=\"emails/x/label\"",
        "PROP-ID=x",
        "PROP-ID=a-1",
        "VALUE=date",
        "VALUE=utc-offset",
        "VALUE=text",
        "VALUE=uri",
        "VALUE=timestamp",
        "ENCODING=b",
        "LABEL=\"a^nb\"",
        "GEO=\"geo:1,2\"",
        "TZ=+0100",
        "TZ=Europe/Berlin",
        "SORT-AS=\"a,b\"",
        "DERIVED=TRUE",
        "LEVEL=expert",
        "INDEX=2",
        "CC=US",
        "X-FOO=bar",
        "MEDIATYPE=image/png",
        "SERVICE-TYPE=x",
        "USERNAME=u",
        "AUTHOR=mailto:a@example.com",
        "AUTHOR-NAME=A",
        "CREATED=20200101T000000Z",
        "CALSCALE=gregorian",
        "PID=1.1",
    ];
    let values = [
        ";",
        ",",
        "\\,",
        "\\;",
        "\\n",
        "\\\\",
        "é",
        "😀",
        "Doe",
        "Jane",
        " ",
        "1985",
        "--0229",
        "20200101T000000Z",
        "+0100",
        "Etc/UTC",
        "geo:1,2",
        "tel:+1-555",
        "x@example.com",
        "http://example.com/a",
        "urn:uuid:1",
        "data:image/png;base64,iVBORw0KGgo",
        "{\"a\":1}",
        "\"x\"",
        "[1]",
        "expert",
    ];
    let mut random = generator(0x9E37_79B9_7F4A_7C15);
    for _ in 0..4000 {
        let mut input = String::from("BEGIN:VCARD\r\nVERSION:4.0\r\n");
        for _ in 0..=random(10) {
            let mut line = String::from(groups[random(groups.len())]);
            line.push_str(names[random(names.len())]);
            for _ in 0..random(4) {
                line.push(';');
                line.push_str(params[random(params.len())]);
            }
            line.push(':');
            for _ in 0..random(6) {
                line.push_str(values[random(values.len())]);
            }
            // Contacts show any line as an address without panicking.
            address_text(&line);
            input.push_str(&line);
            input.push_str("\r\n");
        }
        input.push_str("END:VCARD\r\n");
        let Ok(card) = from_vcard(&input) else {
            continue;
        };
        let written = to_vcard(&card).unwrap();
        let back = from_vcard(&written).unwrap();
        assert_eq!(normalize(&back), normalize(&card), "{input}\n{written}");
    }
}

#[test]
fn dates_convert_both_ways() {
    assert_eq!(
        values::utc_from_vcard("19531015T231000Z").as_deref(),
        Some("1953-10-15T23:10:00Z")
    );
    assert_eq!(
        values::utc_from_vcard("20200101T0030+0100").as_deref(),
        Some("2019-12-31T23:30:00Z")
    );
    assert_eq!(
        values::utc_from_vcard("2020-01-01T00:30:00-05:00").as_deref(),
        Some("2020-01-01T05:30:00Z")
    );
    assert_eq!(values::utc_from_vcard("20200101T003000"), None);
    assert_eq!(values::utc_from_vcard("20200230T000000Z"), None);
    assert_eq!(
        values::utc_to_vcard("2019-12-31T23:30:00Z").as_deref(),
        Some("20191231T233000Z")
    );
    assert_eq!(values::utc_to_vcard("2019-12-31T23:30:00.5Z"), None);
    assert_eq!(values::offset_zone("-0500").as_deref(), Some("Etc/GMT+5"));
    assert_eq!(values::offset_zone("+14").as_deref(), Some("Etc/GMT-14"));
    assert_eq!(values::offset_zone("+0000").as_deref(), Some("Etc/UTC"));
    assert_eq!(values::offset_zone("+1500"), None);
    assert_eq!(values::offset_zone("+0530"), None);
    for (vcard, date) in [
        ("1996", json!({ "year": 1996 })),
        ("1996-04", json!({ "year": 1996, "month": 4 })),
        ("19960415", json!({ "year": 1996, "month": 4, "day": 15 })),
        ("--0229", json!({ "month": 2, "day": 29 })),
    ] {
        assert_eq!(values::anniversary_date(vcard), Some(date.clone()));
        assert_eq!(
            values::anniversary_date_to_vcard(date.as_object().unwrap()).as_deref(),
            Some(vcard)
        );
    }
    for invalid in ["--02", "---15", "19970229", "1996-13"] {
        assert_eq!(values::anniversary_date(invalid), None, "{invalid}");
    }
}
