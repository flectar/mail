//! time-check CHAIN.pem HOST : what a check costs right after the engine was let go, and with it there.
#[cfg(windows)]
fn main() {
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime};
    use std::time::Instant;
    let args: Vec<String> = std::env::args().collect();
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&args[1])
        .unwrap()
        .map(|certificate| certificate.unwrap())
        .collect();
    let name = ServerName::try_from(args[2].clone()).unwrap();
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider).unwrap();
    let check = || {
        let start = Instant::now();
        let result = verifier.verify_server_cert(&chain[0], &chain[1..], &name, &[], UnixTime::now());
        let took = start.elapsed().as_secs_f64() * 1000.0;
        result.unwrap();
        took
    };
    println!("{} ({} certificates), the first check of all: {:.1} ms", args[2], chain.len(), check());
    let (mut gone, mut there) = (Vec::new(), Vec::new());
    for _ in 0..20 {
        assert!(verifier.release_system_engine());
        gone.push(check());
        there.push(check());
    }
    for (label, mut times) in [("after it was let go", gone), ("with the engine there", there)] {
        let all: Vec<String> = times.iter().map(|time| format!("{time:.1}")).collect();
        times.sort_by(f64::total_cmp);
        println!(
            "  {label}: median {:.2} ms, from {:.2} to {:.2}, 20 times: {}",
            (times[9] + times[10]) / 2.0, times[0], times[19], all.join(" ")
        );
    }
}
#[cfg(not(windows))]
fn main() {}
