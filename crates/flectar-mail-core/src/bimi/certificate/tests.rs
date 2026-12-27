use super::*;

const PUBLISHED: &[u8] = include_bytes!("../../../tests/fixtures/bimi/digicert.pem");
const DOMAIN: &[&str] = &["digicert.com"];
/// 2026-12-24, when the fixtures hold.
const THEN: u64 = 1_798_070_400;

fn at(seconds: u64) -> UnixTime {
    UnixTime::since_unix_epoch(Duration::from_secs(seconds))
}

fn lists() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../tests/fixtures/bimi/digicert-issuer.crl").to_vec(),
        include_bytes!("../../../tests/fixtures/bimi/digicert-root.crl").to_vec(),
    ]
}

fn published() -> Chain {
    Chain::from_pem(PUBLISHED).unwrap()
}

#[test]
fn every_root_is_read() {
    assert_eq!(ROOTS.len(), 5);
}

#[test]
fn a_certified_logo_is_taken_from_its_certificate() {
    let logo = published().logo(DOMAIN, at(THEN), &lists()).unwrap();
    assert!(logo.contains("<svg") && logo.contains("tiny-ps"));
    let named = published().revocation_lists(DOMAIN, at(THEN)).unwrap();
    assert_eq!(named.len(), 2, "the certificate's and its issuer's");
    assert!(named.iter().flatten().all(|url| url.ends_with(".crl")));
}

#[test]
fn a_certificate_counts_only_for_the_domain_it_names() {
    for domain in [
        "brand.example",
        "com",
        "notdigicert.com",
        "digicert.com.brand.example",
        "news.digicert.com",
    ] {
        assert_eq!(
            published().logo(&[domain, "other.example"], at(THEN), &lists()),
            Err(Refusal::Invalid("it is for another domain")),
            "{domain}"
        );
    }
    // The certificate of a company counts for a subdomain of it too, when
    // that is where the mail is from.
    let names = ["news.digicert.com", "digicert.com"];
    assert!(published().logo(&names, at(THEN), &lists()).is_ok());
}

/// One that DigiCert revoked, from the public log. Everything else about it
/// is in order.
#[test]
fn a_revoked_certificate_is_refused() {
    let mut chain = published();
    let revoked = include_bytes!("../../../tests/fixtures/bimi/revoked.der");
    chain.certificates[0] = revoked.to_vec().into();
    let domain = &["remonon.com"];
    assert!(chain.revocation_lists(domain, at(THEN)).is_ok());
    assert_eq!(
        chain.logo(domain, at(THEN), &lists()),
        Err(Refusal::Invalid("it was revoked"))
    );
}

#[test]
fn a_certificate_counts_only_while_it_is_valid() {
    let year = 365 * 24 * 60 * 60;
    for time in [THEN - year, THEN + year] {
        assert_eq!(
            published().revocation_lists(DOMAIN, at(time)),
            Err(Refusal::Invalid("no authority for logos vouches for it"))
        );
    }
}

/// Without a list that is still good, a certificate isn't known to be good.
#[test]
fn a_certificate_counts_only_when_it_is_known_not_to_be_revoked() {
    let needed = Err(Refusal::ListsNeeded);
    let lists = lists();
    assert_eq!(published().logo(DOMAIN, at(THEN), &[]), needed);
    assert_eq!(published().logo(DOMAIN, at(THEN), &lists[..1]), needed);
    assert_eq!(published().logo(DOMAIN, at(THEN), &lists[1..]), needed);
    assert_eq!(
        published().logo(DOMAIN, at(THEN), &[lists[0].clone(), b"<html>".to_vec()]),
        needed
    );
    let month = 30 * 24 * 60 * 60;
    assert_eq!(published().logo(DOMAIN, at(THEN + month), &lists), needed);
}

/// Lists come over plain HTTP, where anyone on the way can change them. That
/// must not turn a good certificate into a bad one.
#[test]
fn a_damaged_list_is_asked_for_again() {
    for list in 0..2 {
        let good = lists();
        for place in [good[list].len() - 1, good[list].len() / 2, 40, 0] {
            let mut lists = good.clone();
            lists[list][place] ^= 1;
            assert_eq!(
                published().logo(DOMAIN, at(THEN), &lists),
                Err(Refusal::ListsNeeded),
                "byte {place} of list {list}"
            );
        }
    }
}

/// A list that runs out ends what it said, to the second.
#[test]
fn a_logo_holds_until_a_list_or_certificate_expires() {
    let (chain, lists) = (published(), lists());
    let day = Duration::from_secs(24 * 60 * 60);
    assert_eq!(chain.holds_for(DOMAIN, at(THEN), &lists, day), day);
    let month = chain.holds_for(DOMAIN, at(THEN), &lists, 30 * day);
    assert!(day < month && month < 30 * day);
    let end = THEN + month.as_secs();
    assert!(chain.logo(DOMAIN, at(end), &lists).is_ok());
    assert_eq!(
        chain.logo(DOMAIN, at(end + 1), &lists),
        Err(Refusal::ListsNeeded)
    );
}

#[test]
fn a_changed_certificate_is_refused() {
    let mut chain = published();
    let mut changed = chain.certificates[0].to_vec();
    // A byte of the logo.
    let logo = changed
        .windows(5)
        .position(|bytes| bytes == b"data:")
        .unwrap();
    changed[logo + 200] ^= 1;
    chain.certificates[0] = changed.into();
    assert_eq!(
        chain.logo(DOMAIN, at(THEN), &lists()),
        Err(Refusal::Invalid("no authority for logos vouches for it"))
    );
}

/// The certificates a website shows say nothing about logos, whoever issued
/// them.
#[test]
fn a_certificate_no_logo_authority_issued_is_refused() {
    let refusal = Err(Refusal::Invalid("no authority for logos vouches for it"));
    let website = [
        include_bytes!("../../../tests/fixtures/tls/path-server.pem").as_slice(),
        include_bytes!("../../../tests/fixtures/tls/path-intermediate.pem"),
    ];
    let mut website = Chain::from_pem(&website.concat()).unwrap();
    assert_eq!(website.revocation_lists(&["localhost"], at(THEN)), refusal);
    // Not even if the same authority issued logos: the certificate would
    // have to be for one.
    let root = include_bytes!("../../../tests/fixtures/tls/path-root.pem");
    let root = CertificateDer::from_pem_slice(root).unwrap();
    let root = webpki::anchor_from_trusted_cert(&root).unwrap().to_owned();
    website.roots = vec![root].leak();
    assert_eq!(website.revocation_lists(&["localhost"], at(THEN)), refusal);
    let certificate = EndEntityCert::try_from(&website.certificates[0]).unwrap();
    let as_website = certificate.verify_for_usage(
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .all,
        website.roots,
        &website.certificates[1..],
        at(THEN),
        KeyUsage::server_auth(),
        None,
        None,
    );
    assert!(as_website.is_ok());

    // A certificate that issues others is none for a logo either.
    let mut chain = published();
    chain.certificates.remove(0);
    assert!(matches!(
        chain.logo(DOMAIN, at(THEN), &lists()),
        Err(Refusal::Invalid(_))
    ));
}

/// Some certificates hold a logo that no register has as it is.
#[test]
fn a_certificate_says_how_its_logo_was_checked() {
    let chain = published();
    assert_eq!(
        mark_type(&chain.certificates[0]),
        Some(&b"Registered Mark"[..])
    );
    assert_eq!(mark_type(&chain.certificates[1]), None);
    let name = |mark: &str| {
        let attribute = |id: &[u8], text: &str| {
            let pair = [der(OBJECT_IDENTIFIER, id), der(0x0c, text.as_bytes())];
            der(0x31, &der(SEQUENCE, &pair.concat()))
        };
        [attribute(&[85, 4, 3], "Brand"), attribute(MARK_TYPE, mark)].concat()
    };
    let checked = |mark| CHECKED_MARKS.contains(&attribute(&name(mark), MARK_TYPE).unwrap());
    for mark in ["Registered Mark", "Government Mark"] {
        assert!(checked(mark), "{mark}");
    }
    for mark in [
        "Prior Use Mark",
        "Modified Registered Mark",
        "Provisional Mark",
        "registered mark",
        "",
    ] {
        assert!(!checked(mark), "{mark}");
    }
}

#[test]
fn what_is_no_certificate_is_refused() {
    assert!(Chain::from_pem(b"").is_none());
    assert!(Chain::from_pem(b"<svg/>").is_none());
    assert!(Chain::from_pem(&PUBLISHED.repeat(3)).is_none());
}

#[test]
fn a_name_stands_for_its_domain_or_its_record() {
    assert!(names_domain("Brand.example", "brand.example"));
    assert!(names_domain("default._bimi.brand.example", "brand.example"));
    assert!(!names_domain("other._bimi.brand.example", "brand.example"));
    assert!(!names_domain("*.example", "brand.example"));
    assert!(!names_domain("mail.brand.example", "brand.example"));
}

/// A value in DER.
fn der(tag: u8, contents: &[u8]) -> Vec<u8> {
    let length = u32::try_from(contents.len()).unwrap().to_be_bytes();
    [&[tag, 0x83], &length[1..], contents].concat()
}

/// A logotype extension for a logo at `address`, with the hash of `logo`.
fn logotype(address: &str, logo: &[u8]) -> Vec<u8> {
    let sha256 = der(
        SEQUENCE,
        &der(OBJECT_IDENTIFIER, &[96, 134, 72, 1, 101, 3, 4, 2, 1]),
    );
    let digest = ring::digest::digest(&ring::digest::SHA256, logo);
    let hash = [sha256, der(OCTET_STRING, digest.as_ref())].concat();
    let details = [
        der(IA5_STRING, b"image/svg+xml"),
        der(SEQUENCE, &der(SEQUENCE, &hash)),
        der(SEQUENCE, &der(IA5_STRING, address.as_bytes())),
    ]
    .concat();
    let images = der(SEQUENCE, &der(SEQUENCE, &der(SEQUENCE, &details)));
    der(SEQUENCE, &der(0xa2, &der(0xa0, &images)))
}

#[test]
fn only_a_logo_inside_the_certificate_is_taken() {
    let address = |bytes: &[u8]| {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        format!("data:image/svg+xml;base64,{data}")
    };
    let inside = logotype(&address(b"<svg/>"), b"<svg/>");
    assert_eq!(embedded_logo(&inside).unwrap(), "<svg/>");
    let linked = logotype("https://logo.example/a.svg", b"<svg/>");
    assert_eq!(embedded_logo(&linked), None);
    let png = logotype("data:image/png;base64,AAAA", &[0; 3]);
    assert_eq!(embedded_logo(&png), None);
    // One that isn't what the authority took the hash of.
    let other = logotype(&address(b"<svg/>"), b"<svg />");
    assert_eq!(embedded_logo(&other), None);
    let lines = logotype(&address(b"<svg>\r\n</svg>"), b"<svg>\n</svg>");
    assert_eq!(embedded_logo(&lines).unwrap(), "<svg>\r\n</svg>");
    // A small file that unpacks to a large one.
    let large = vec![b' '; 64 * 1024 * 1024];
    let mut packed = Vec::new();
    flate2::read::GzEncoder::new(large.as_slice(), flate2::Compression::best())
        .read_to_end(&mut packed)
        .unwrap();
    assert_eq!(embedded_logo(&logotype(&address(&packed), &large)), None);
}

#[test]
fn damaged_values_are_refused() {
    let whole = logotype("data:image/svg+xml;base64,PHN2Zy8+", b"<svg/>");
    assert_eq!(embedded_logo(&whole).unwrap(), "<svg/>");
    for end in 0..whole.len() {
        assert_eq!(embedded_logo(&whole[..end]), None);
        assert_eq!(extension(&whole[..end], LOGOTYPE), None);
    }
    assert_eq!(value(&[SEQUENCE, 0x84, 0xff, 0xff, 0xff, 0xff]), None);
    assert_eq!(value(&[SEQUENCE, 0x80]), None);
}
