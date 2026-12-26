use super::super::parse_message;
use super::*;
use crate::models::SenderVerification;

/// What `results` in the server's field say of mail from hello@mail.shop.example.
fn doubt(results: &str) -> Option<SenderDoubt> {
    let raw = format!(
        "Authentication-Results: mx.example.net;\r\n {results}\r\n\
         From: Shop <hello@mail.shop.example>\r\nSubject: hi\r\n\r\nbody"
    );
    parse_message(raw.as_bytes()).unwrap().headers.sender_doubt
}

fn reason_of(results: &str) -> Option<DoubtReason> {
    doubt(results).map(|doubt| doubt.reason)
}

fn through(domain: &str) -> Option<DoubtReason> {
    Some(DoubtReason::Through(domain.into()))
}

const UNCONFIRMED: Option<DoubtReason> = Some(DoubtReason::Unconfirmed);
const UNCLEAR: Option<DoubtReason> = Some(DoubtReason::Unclear);

/// `expected` for each field.
fn all(expected: Option<DoubtReason>, fields: &[&str]) {
    for field in fields {
        assert_eq!(reason_of(field), expected, "{field}");
    }
}

#[test]
fn a_message_without_results_has_no_line() {
    let raw = "From: hello@mail.shop.example\r\nSubject: hi\r\n\r\nbody";
    let headers = parse_message(raw.as_bytes()).unwrap().headers;
    assert_eq!(headers.sender_doubt, None);
}

#[test]
fn a_confirmed_sender_has_no_line() {
    all(
        None,
        &[
            "dkim=pass header.i=@shop.example header.s=s1 header.b=AbCdEf12; \
           spf=fail smtp.mailfrom=lists.example.org; \
           dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=shop.example",
        ],
    );
}

#[test]
fn a_pass_of_microsofts_own_check_has_no_line() {
    // 130: "ARC result from a trusted ARC sealer overrode the DMARC failure".
    all(
        None,
        &[
            "spf=fail (sender IP is 192.0.2.1) smtp.mailfrom=lists.example.org; \
             dkim=fail (body hash did not verify) header.d=shop.example; \
             dmarc=fail action=oreject header.from=mail.shop.example;compauth=pass reason=130",
            "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=example.org; \
             dkim=none (message not signed) header.d=none;dmarc=none action=none \
             header.from=mail.shop.example;compauth=pass reason=109",
        ],
    );
}

#[test]
fn a_bounce_or_mail_another_system_received_first_has_no_line() {
    for because in ["501", "502", "905"] {
        let field = format!(
            "spf=fail (sender IP is 192.0.2.1) smtp.mailfrom=mail.shop.example; \
             dkim=none (message not signed) header.d=none;dmarc=fail action=oreject \
             header.from=mail.shop.example;compauth=none reason={because}"
        );
        assert_eq!(reason_of(&field), None, "{because}");
    }
    // Any other message it didn't check goes by the single checks.
    assert_eq!(
        reason_of(
            "spf=fail smtp.mailfrom=mail.shop.example; dkim=none header.d=none; \
             dmarc=none action=none header.from=mail.shop.example; compauth=none reason=405"
        ),
        UNCONFIRMED
    );
}

/// What a field without a server's name says of mail from
/// hello@mail.shop.example, and who it confirms.
fn unnamed(field: &str) -> (Option<DoubtReason>, SenderVerification) {
    let raw = format!(
        "Authentication-Results: {field}\r\n\
         From: Shop <hello@mail.shop.example>\r\nSubject: hi\r\n\r\nbody"
    );
    let headers = parse_message(raw.as_bytes()).unwrap().headers;
    let reason = headers.sender_doubt.map(|doubt| doubt.reason);
    (reason, headers.sender_verification)
}

/// The five examples of
/// https://learn.microsoft.com/en-us/defender-office-365/email-authentication-about
/// with other domains.
#[test]
fn microsofts_examples_with_a_domain_between_the_results_are_read() {
    let another = "spf=none (sender IP is 192.0.2.8)\r\n  \
         smtp.mailfrom=example.org; mail.shop.example; dkim=pass\r\n  \
         (signature was verified) header.d=example.org;\r\n  \
         mail.shop.example; dmarc=none action=none header.from=mail.shop.example;\r\n  \
         compauth=fail reason=001";
    let no_records = "spf=none (sender IP is 192.0.2.4)\r\n  \
         smtp.mailfrom=mail.shop.example; example.net; dkim=none\r\n  \
         (message not signed) header.d=none; example.net; dmarc=none\r\n  \
         action=none header.from=mail.shop.example; compauth=fail reason=001";
    let own_spf = "spf=pass (sender IP is 192.0.2.4)\r\n  \
         smtp.mailfrom=mail.shop.example; example.net; dkim=none\r\n  \
         (message not signed) header.d=none; example.net; dmarc=bestguesspass\r\n  \
         action=none header.from=mail.shop.example; compauth=pass reason=109";
    let own_signature = "spf=none (sender IP is 192.0.2.4)\r\n  \
         smtp.mailfrom=mail.shop.example; example.net; dkim=pass\r\n  \
         (signature was verified) header.d=outbound.mail.shop.example;\r\n  \
         example.net; dmarc=bestguesspass action=none\r\n  \
         header.from=mail.shop.example; compauth=pass reason=109";
    for (field, expected) in [
        (another, through("example.org")),
        (no_records, UNCONFIRMED),
        (own_spf, None),
        (own_signature, None),
        // The page has the first one again at its end.
        (another, through("example.org")),
    ] {
        assert_eq!(unnamed(field).0, expected, "{field}");
    }
}

#[test]
fn a_domain_between_the_results_confirms_nobody_and_adds_no_line() {
    for field in [
        "spf=pass smtp.mailfrom=shop.example; Example.net; dkim=pass header.d=shop.example; \
         example.net; dmarc=pass action=none header.from=mail.shop.example; compauth=pass reason=100",
        // Microsoft's own check passed, whatever the others say.
        "spf=fail smtp.mailfrom=lists.example.org; example.net; dkim=fail header.d=shop.example; \
         example.net; dmarc=fail action=oreject header.from=mail.shop.example; \
         compauth=pass reason=130",
    ] {
        assert_eq!(unnamed(field), (None, SenderVerification::None), "{field}");
    }
}

#[test]
fn only_one_plain_domain_may_stand_between_the_results() {
    for word in [
        "example.net; dkim=none; example.com",
        "a@example.net",
        "example.net (a)",
        "example.net a",
        "example",
        "\"example.net\"",
    ] {
        let field = format!(
            "spf=pass smtp.mailfrom=mail.shop.example; {word}; \
             dmarc=none action=none header.from=mail.shop.example"
        );
        assert_eq!(unnamed(&field).0, UNCLEAR, "{word}");
    }
    // A server that names itself writes none.
    all(
        UNCLEAR,
        &["spf=pass smtp.mailfrom=mail.shop.example; example.net; dkim=none"],
    );
}

#[test]
fn a_field_that_does_not_read_is_unclear() {
    all(
        UNCLEAR,
        &[
            "dmarc=pass header.from=shop.example; dmarc=fail header.from=shop.example",
            "spf=pass (a smtp.mailfrom=shop.example",
        ],
    );
}

#[test]
fn a_result_for_another_sender_is_unclear() {
    all(
        UNCLEAR,
        &["spf=pass smtp.mailfrom=example.org; \
           dmarc=fail (p=REJECT sp=REJECT dis=NONE) header.from=example.org"],
    );
}

#[test]
fn a_domain_that_asks_for_strictness_gets_the_full_line() {
    let gmail = |comment: &str| {
        format!(
            "spf=pass (example.org: domain of a@example.org designates 192.0.2.1 as permitted \
             sender) smtp.mailfrom=a@example.org; dmarc=fail {comment} header.from=shop.example"
        )
    };
    let microsoft = |action: &str| {
        format!(
            "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=example.org; dkim=none (message not \
             signed) header.d=none;dmarc=fail action={action} header.from=mail.shop.example"
        )
    };
    let strict = [
        gmail("(p=REJECT sp=REJECT dis=QUARANTINE)"),
        gmail("(p=QUARANTINE sp=NONE dis=NONE)"),
        gmail("(p=NONE sp=REJECT dis=REJECT)"),
        microsoft("quarantine"),
        microsoft("reject"),
        microsoft("oreject"),
        microsoft("pct.reject"),
    ];
    for field in &strict {
        assert_eq!(reason_of(field), UNCONFIRMED, "{field}");
    }
    let mild = [
        gmail("(p=NONE sp=NONE dis=NONE)"),
        gmail("(p=NONE sp=REJECT dis=NONE)"),
        gmail(""),
        microsoft("none"),
        microsoft("pct.quarantine"),
    ];
    for field in &mild {
        assert_eq!(reason_of(field), through("example.org"), "{field}");
    }
}

/// The other checks don't matter once Microsoft's own says fail.
#[test]
fn a_failure_of_microsofts_own_check_goes_by_its_reason() {
    let field = |mailfrom: &str, because: &str| {
        format!(
            "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom={mailfrom}; dkim=none (message not \
             signed) header.d=none;dmarc=none action=none header.from=mail.shop.example;\
             compauth=fail reason={because}"
        )
    };
    for because in ["000", "002", "010", "601"] {
        assert_eq!(
            reason_of(&field("example.org", because)),
            UNCONFIRMED,
            "{because}"
        );
    }
    for because in ["001", "602"] {
        assert_eq!(
            reason_of(&field("example.org", because)),
            through("example.org"),
            "{because}"
        );
        assert_eq!(
            reason_of(&field("mail.shop.example", because)),
            UNCONFIRMED,
            "{because}"
        );
    }
}

#[test]
fn mail_through_another_domain_names_it() {
    // SPF's domain is the last server's, so it comes first.
    all(
        through("lists.example.org"),
        &[
            "dkim=pass header.i=@news.example.net; \
             spf=pass smtp.mailfrom=list-bounces@Lists.Example.org; \
             dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=shop.example",
            "dkim=pass header.d=lists.example.org; spf=fail smtp.mailfrom=shop.example; dmarc=none",
            "spf=pass smtp.helo=lists.example.org; dkim=none",
            "spf=softfail smtp.mailfrom=shop.example; dkim=pass header.i=@lists.example.org; \
             compauth=softpass reason=201",
        ],
    );
}

#[test]
fn a_domain_of_the_same_organization_has_no_line() {
    all(
        None,
        &[
            "spf=pass smtp.mailfrom=shop.example; dkim=none",
            "spf=pass smtp.mailfrom=bounce.shop.example; dkim=none; dmarc=none",
            "spf=none; dkim=pass header.d=news.shop.example",
            "spf=pass smtp.mailfrom=shop.example; dmarc=bestguesspass action=none \
             header.from=mail.shop.example",
            "spf=pass smtp.mailfrom=shop.example; dmarc=pass header.from=shop.example",
            "spf=pass smtp.mailfrom=bounce.shop.example; \
             dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=mail.shop.example",
        ],
    );
    // Neighbors under a suffix anyone can register below are no organization.
    assert!(!same_organization("one.co.uk", "two.co.uk"));
    assert!(same_organization("Mail.one.co.uk", "bounce.one.co.uk."));
}

#[test]
fn microsofts_soft_pass_alone_has_no_line() {
    all(
        None,
        &[
            "spf=none smtp.mailfrom=mail.shop.example; dkim=none header.d=none; \
           dmarc=none action=none header.from=mail.shop.example; compauth=softpass reason=202",
        ],
    );
}

#[test]
fn a_check_that_could_not_run_is_unclear() {
    all(
        UNCLEAR,
        &[
            "spf=temperror smtp.mailfrom=shop.example; dkim=none",
            "spf=none; dkim=temperror header.d=shop.example",
            "spf=temperror smtp.mailfrom=bounce.shop.example; dkim=none",
            "spf=fail smtp.mailfrom=shop.example; dmarc=temperror action=none \
             header.from=mail.shop.example",
            "spf=fail smtp.mailfrom=shop.example; dmarc=none action=temperror \
             header.from=mail.shop.example",
            // Something passed, and the server doesn't say for whom.
            "spf=pass; dkim=none",
        ],
    );
}

#[test]
fn a_check_of_another_domain_that_could_not_run_does_not_count() {
    all(
        UNCONFIRMED,
        &[
            "spf=fail smtp.mailfrom=shop.example; dkim=temperror header.d=example.org",
            "spf=temperror smtp.mailfrom=lists.example.org; dkim=none",
        ],
    );
}

#[test]
fn mail_that_nothing_confirms_gets_the_full_line() {
    all(
        UNCONFIRMED,
        &[
            "spf=fail smtp.mailfrom=shop.example; dkim=none; dmarc=none",
            "spf=softfail smtp.mailfrom=shop.example; dkim=none",
            "spf=neutral smtp.mailfrom=shop.example",
            "spf=none smtp.mailfrom=shop.example; dkim=none; dmarc=none",
            "spf=permerror smtp.mailfrom=shop.example",
            "dkim=fail header.d=shop.example",
            "dmarc=fail (p=NONE sp=NONE dis=NONE) header.from=shop.example",
        ],
    );
}

#[test]
fn a_server_that_checked_nothing_has_no_line() {
    all(
        None,
        &[
            "none",
            "arc=none",
            "dkim=none (message not signed) header.d=none;dmarc=none action=none \
             header.from=mail.shop.example;",
        ],
    );
}

#[test]
fn the_checks_that_failed_are_listed() {
    let failed = |field| doubt(field).unwrap().failed;
    assert_eq!(
        failed(
            "spf=fail smtp.mailfrom=shop.example; dkim=fail header.d=shop.example; \
             dmarc=fail header.from=shop.example"
        ),
        FailedChecks {
            spf: true,
            dkim: true,
            dmarc: true
        }
    );
    assert_eq!(
        failed("spf=pass smtp.mailfrom=example.org; dkim=none; dmarc=none"),
        FailedChecks::default()
    );
}

/// The policy counts only right after DMARC's own result.
#[test]
fn a_policy_elsewhere_in_the_field_counts_for_nothing() {
    all(
        through("example.org"),
        &["spf=pass (p=REJECT) smtp.mailfrom=example.org (p=REJECT); \
           dmarc=fail (p=NONE) header.from=shop.example (p=REJECT)"],
    );
}
