//! store-check FIXTURES : the verifier itself, right after certutil changed a store. Changes the machine's stores: for a throwaway runner only.
#[cfg(windows)]
fn main() {
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use std::{process::Command, time::{Duration, Instant}};
    let folder = std::env::args().nth(1).unwrap();
    let file = |name: &str| format!("{folder}/{name}").replace('/', "\\");
    let (server, middle, root) = (file("root1-int1-ee_example.com-good.crt"), file("root1-int1.crt"), file("root1.crt"));
    let read = |name: &str| CertificateDer::from(std::fs::read(name).unwrap());
    let (leaf, chain) = (read(&server), [read(&middle)]);
    let name = ServerName::try_from("example.com").unwrap();
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider).unwrap();
    let now = UnixTime::since_unix_epoch(Duration::from_secs(1_788_954_730));
    let check = || {
        let start = Instant::now();
        let result = verifier.verify_server_cert(&leaf, &chain, &name, &[], now);
        (result.map(|_| ()), start.elapsed().as_secs_f64() * 1000.0)
    };
    let id = |path: &str| {
        let out = Command::new("certutil").args(["-hashfile", path, "SHA1"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().nth(1).unwrap().replace(' ', "")
    };
    let (leaf_id, root_id) = (id(&server), id(&root));
    println!("before: {:?}", check());
    let mut wrong = 0;
    for _ in 0..3 {
        for (what, args, trusted) in [
            ("root added", vec!["-addstore", "Root", &root], true),
            ("distrusted on the computer", vec!["-addstore", "Disallowed", &server], false),
            ("no longer", vec!["-delstore", "Disallowed", &leaf_id], true),
            ("distrusted for the user", vec!["-user", "-addstore", "Disallowed", &server], false),
            ("no longer", vec!["-user", "-delstore", "Disallowed", &leaf_id], true),
            ("root removed", vec!["-delstore", "Root", &root_id], false),
        ] {
            assert!(Command::new("certutil").args(&args).output().unwrap().status.success(), "{args:?}");
            let (result, took) = check();
            wrong += usize::from(result.is_ok() != trusted);
            println!("{what:28} {result:?} {took:.1} ms, once more {:.2} ms", check().1);
        }
    }
    println!("wrong: {wrong}");
    std::process::exit(wrong.min(1) as i32);
}
#[cfg(not(windows))]
fn main() {}
