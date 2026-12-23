//! Finite-field Diffie-Hellman key exchange (DHE) in TLS 1.2, for the mail
//! servers an account allows it (#721): servers such as Sina's that offer
//! neither TLS 1.3 nor ECDHE, only DHE.
//!
//! RFC 10015 3 retires DHE in TLS 1.2 because a client can't check the
//! group a server picks. Here the client doesn't have to: it accepts only
//! the groups listed in `GROUPS`, each checked by hand beforehand (a safe
//! prime of at least 2048 bits) and compared byte for byte. It never offers
//! them in its supported groups, so a server picks one only by sending it.
//!
//! The private key is a full-length exponent in [1, q-1] (SP 800-56A r3
//! 5.6.1.1.4), used for one handshake. The server's key has to satisfy
//! 1 < Y < p-1 (RFC 7919 3 and 5.1, SP 800-56A r3 5.6.2.3.2). Y^q = 1 isn't
//! required: in Sina's group 2 generates the whole group, so half of honest
//! keys fail it. Arithmetic runs in constant time (crypto-bigint), and the
//! secrets are wiped after use (RFC 7919 8.8).

use crypto_bigint::modular::{ConstMontyForm, ConstMontyParams};
use crypto_bigint::{CtEq, CtLt, U2048, const_monty_params};
use rustls::crypto::{
    ActiveKeyExchange, CipherSuiteCommon, CryptoProvider, KeyExchangeAlgorithm, SecureRandom,
    SharedSecret, SupportedKxGroup,
};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::{
    CipherSuite, NamedGroup, PeerMisbehaved, ProtocolVersion, SupportedCipherSuite,
    Tls12CipherSuite,
};
use std::fmt;
use std::marker::PhantomData;
use std::sync::LazyLock;
use zeroize::Zeroizing;

const LIMBS: usize = U2048::LIMBS;
/// The size of a 2048-bit group's elements.
const BYTES: usize = 256;

/// Sina's group: the 2048-bit prime and generator 2 of imap.sina.com,
/// pop.sina.com, imap.sina.cn and imap.vip.sina.com, read from their
/// ServerKeyExchange on 2026-12-18. p and (p-1)/2 are prime, so p is a safe
/// prime, and as p = 3 (mod 8), 2 generates the group of order p-1.
const SINA_P_HEX: &str = "9bd9cc566101bf4cc25082fb0ccc080ead733ad8019ceb201bdcd195ac655785c945d668a5caa8b6ed8fa7ed07f97e85b19986f0675951481cbec90f87e9b3650f5095fde5f32db764eadb6c232a0c4d3325e86642e01cdf942d4538aefa8912338f28f8b28571157da1a4f49b8fa3f8c6e0d0512f5d5f480f61a31862327470475c38a0f9b6551561a4ba355718354b99ad85ae2d771bd824040f99aff15546e0aa7896bb261f4fb3718f201321afce8fae11b9c09d483261348ed2b4d3be16fe8a4b186302525d00147c37e7d0896d297bc96f6f2f9701eac7edc45da3601b205a7117ee8b69ca02b7f365695c585c248e26f92293b69c44ce4f77c0865db3";

const_monty_params!(SinaModulus, U2048, SINA_P_HEX, "Sina's 2048-bit prime.");

static SINA_P: [u8; BYTES] = bytes(SINA_P_HEX);

static SINA: PinnedGroup<SinaModulus> = PinnedGroup::new("Sina 2048-bit", &SINA_P);

/// The groups a server may pick, in an account's connections to the servers
/// it allows DHE. A group joins only after the same checks as Sina's.
static GROUPS: [&'static dyn SupportedKxGroup; 1] = [&SINA];

/// The name rustls knows the groups by: the first of RFC 7919's codes for
/// private use (508 to 511). It is never sent, and being in the FFDHE range
/// it tells rustls the group is DHE, for which TLS 1.2 strips the leading
/// zeros of the shared secret (RFC 5246 8.1.2).
const PRIVATE_USE: u16 = 0x01fc;

/// TLS_DHE_RSA_WITH_AES_256_GCM_SHA384, made of ring's ECDHE suite with the
/// same cipher and hash, as rustls's own DHE tests make it.
static DHE_RSA_WITH_AES_256_GCM_SHA384: Tls12CipherSuite = dhe(
    &rustls::crypto::ring::cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
    CipherSuite::TLS_DHE_RSA_WITH_AES_256_GCM_SHA384,
);

/// TLS_DHE_RSA_WITH_AES_128_GCM_SHA256, likewise.
static DHE_RSA_WITH_AES_128_GCM_SHA256: Tls12CipherSuite = dhe(
    &rustls::crypto::ring::cipher_suite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
    CipherSuite::TLS_DHE_RSA_WITH_AES_128_GCM_SHA256,
);

/// The DHE suites, after every other suite: a server that offers ECDHE or
/// TLS 1.3 gets those. No static RSA or CBC suite, which rustls doesn't have.
static SUITES: [SupportedCipherSuite; 2] = [
    SupportedCipherSuite::Tls12(&DHE_RSA_WITH_AES_256_GCM_SHA384),
    SupportedCipherSuite::Tls12(&DHE_RSA_WITH_AES_128_GCM_SHA256),
];

const fn dhe(ecdhe: &'static SupportedCipherSuite, suite: CipherSuite) -> Tls12CipherSuite {
    match ecdhe {
        SupportedCipherSuite::Tls12(ecdhe) => Tls12CipherSuite {
            common: CipherSuiteCommon {
                suite,
                ..ecdhe.common
            },
            kx: KeyExchangeAlgorithm::DHE,
            ..**ecdhe
        },
        SupportedCipherSuite::Tls13(_) => panic!("not a TLS 1.2 suite"),
    }
}

/// Whether `suite` is one of the DHE suites.
pub(super) fn is_dhe(suite: SupportedCipherSuite) -> bool {
    SUITES.iter().any(|dhe| dhe.suite() == suite.suite())
}

/// `base` with the DHE suites and groups after its own, for a server that
/// is allowed DHE.
pub(super) fn with_dhe(base: &CryptoProvider) -> CryptoProvider {
    let mut provider = base.clone();
    provider.cipher_suites.extend(SUITES);
    provider.kx_groups.extend(GROUPS);
    provider
}

/// `base` offering only the DHE suites, to find out whether a server that
/// turned the other suites down offers DHE with a group listed here. It keeps
/// its ECDHE groups, which can't be used without an ECDHE suite, so that the
/// supported groups it sends aren't empty.
pub(super) fn only_dhe(base: &CryptoProvider) -> CryptoProvider {
    let mut provider = base.clone();
    provider.cipher_suites = SUITES.to_vec();
    provider.kx_groups.extend(GROUPS);
    provider
}

/// The operating system's random numbers, through ring as for every other
/// key of the app's connections.
fn random() -> &'static dyn SecureRandom {
    static RANDOM: LazyLock<&'static dyn SecureRandom> =
        LazyLock::new(|| rustls::crypto::ring::default_provider().secure_random);
    *RANDOM
}

/// A 2048-bit group listed in advance, whose modulus is `M`.
struct PinnedGroup<M> {
    name: &'static str,
    /// p, big-endian, without leading zeros.
    p: &'static [u8; BYTES],
    modulus: PhantomData<M>,
}

impl<M> PinnedGroup<M> {
    const fn new(name: &'static str, p: &'static [u8; BYTES]) -> Self {
        Self {
            name,
            p,
            modulus: PhantomData,
        }
    }
}

impl<M> fmt::Debug for PinnedGroup<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// The generator of every group here.
const G: [u8; 1] = [2];

impl<M: ConstMontyParams<LIMBS>> PinnedGroup<M> {
    fn modulus() -> U2048 {
        *M::PARAMS.modulus().as_ref()
    }

    /// (p-1)/2. p is odd, so that's p shifted right by one.
    fn q() -> U2048 {
        Self::modulus().shr_vartime(1)
    }

    /// A private key, uniform in [1, q-1]: random numbers of q's length until
    /// one is in range (SP 800-56A r3 5.6.1.1.4, testing candidates). More
    /// than half of them are, and a rejected one tells nothing about the key.
    fn private_key(&self) -> Result<Zeroizing<U2048>, rustls::Error> {
        let q = Self::q();
        let excess = U2048::BITS - q.bit_width_vartime();
        let mut bytes = Zeroizing::new([0u8; BYTES]);
        loop {
            random().fill(&mut bytes[..])?;
            for (index, byte) in bytes.iter_mut().enumerate() {
                let bits = u32::try_from(index).unwrap_or(u32::MAX).saturating_mul(8);
                if bits + 8 <= excess {
                    *byte = 0;
                } else if bits < excess {
                    *byte &= 0xff >> (excess - bits);
                }
            }
            let candidate = Zeroizing::new(U2048::from_be_slice(&bytes[..]));
            if (candidate.is_nonzero() & candidate.ct_lt(&q)).to_bool() {
                return Ok(candidate);
            }
        }
    }

    /// The exchange with private key `x`.
    fn exchange(&self, x: Zeroizing<U2048>) -> Box<dyn ActiveKeyExchange>
    where
        M: Send + Sync + 'static,
    {
        let g = ConstMontyForm::<M, LIMBS>::new(&U2048::from_u8(G[0]));
        let public = g.pow(&*x).retrieve();
        Box::new(Exchange::<M> {
            p: self.p,
            pub_key: public.to_be_bytes().as_ref().to_vec(),
            x,
            modulus: PhantomData,
        })
    }

    /// The peer's public key `bytes`, if 1 < Y < p-1 (RFC 7919 3 and 5.1).
    /// Leading zeros are allowed, as the value is what counts.
    fn peer_key(bytes: &[u8]) -> Option<U2048> {
        let start = bytes
            .iter()
            .position(|byte| *byte != 0)
            .unwrap_or(bytes.len());
        let value = &bytes[start..];
        if value.len() > BYTES {
            return None;
        }
        let mut padded = [0u8; BYTES];
        padded[BYTES - value.len()..].copy_from_slice(value);
        let y = U2048::from_be_slice(&padded);
        let p_minus_one = Self::modulus().wrapping_sub(&U2048::ONE);
        (y.cmp_vartime(&U2048::ONE).is_gt() && y.cmp_vartime(&p_minus_one).is_lt()).then_some(y)
    }
}

impl<M: ConstMontyParams<LIMBS> + Send + Sync + 'static> SupportedKxGroup for PinnedGroup<M> {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        let x = self.private_key()?;
        Ok(self.exchange(x))
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        Some(FfdheGroup::from_params_trimming_leading_zeros(self.p, &G))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::from(PRIVATE_USE)
    }

    /// Never offered: not in the supported groups of a ClientHello, and not
    /// in TLS 1.3. rustls's TLS 1.2 client still finds the group by its p and
    /// g when a server sends them.
    fn usable_for_version(&self, _version: ProtocolVersion) -> bool {
        false
    }
}

/// One key exchange in progress.
struct Exchange<M> {
    /// The group's p.
    p: &'static [u8; BYTES],
    pub_key: Vec<u8>,
    x: Zeroizing<U2048>,
    modulus: PhantomData<M>,
}

impl<M: ConstMontyParams<LIMBS> + Send + Sync> ActiveKeyExchange for Exchange<M> {
    /// The shared secret, left-padded to the size of p as TLS 1.3 has it.
    /// rustls strips the leading zeros for TLS 1.2 (RFC 5246 8.1.2).
    ///
    /// RFC 7919 3 asks a client to answer an invalid Y with
    /// handshake_failure, and suggests insufficient_security for a group it
    /// doesn't know. rustls sends illegal_parameter in both cases (its TLS
    /// 1.2 client, which maps this error and an unknown p and g to that
    /// alert). Only the alert differs: the handshake fails closed either
    /// way, before any application data.
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, rustls::Error> {
        let invalid = || rustls::Error::from(PeerMisbehaved::InvalidKeyShare);
        let y = PinnedGroup::<M>::peer_key(peer_pub_key).ok_or_else(invalid)?;
        let z = Zeroizing::new(ConstMontyForm::<M, LIMBS>::new(&y).pow(&*self.x));
        let z = Zeroizing::new(z.retrieve());
        // SP 800-56A r3 5.7.1.1: z <= 1 or z = p-1 is an error. It can't
        // happen with a valid Y, but the check costs nothing.
        let p_minus_one = PinnedGroup::<M>::modulus().wrapping_sub(&U2048::ONE);
        if (z.ct_lt(&U2048::from_u8(2)) | z.ct_eq(&p_minus_one)).to_bool() {
            return Err(invalid());
        }
        let bytes = Zeroizing::new(z.to_be_bytes());
        Ok(SharedSecret::from(bytes.as_ref()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        Some(FfdheGroup::from_params_trimming_leading_zeros(self.p, &G))
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::from(PRIVATE_USE)
    }
}

/// `hex`, 512 hex digits, as bytes.
const fn bytes(hex: &str) -> [u8; BYTES] {
    const fn digit(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => panic!("not a lowercase hex digit"),
        }
    }
    let hex = hex.as_bytes();
    assert!(hex.len() == 2 * BYTES);
    let mut bytes = [0u8; BYTES];
    let mut index = 0;
    while index < BYTES {
        bytes[index] = (digit(hex[2 * index]) << 4) | digit(hex[2 * index + 1]);
        index += 1;
    }
    bytes
}

#[cfg(test)]
#[path = "ffdhe_tests.rs"]
mod tests;
