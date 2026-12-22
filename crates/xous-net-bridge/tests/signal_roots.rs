use std::sync::Arc;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, DnValue, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256,
    PKCS_ED25519, SignatureAlgorithm,
};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{ServerName, UnixTime};
use xous_net_bridge::signal_production_roots;

const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const ED25519: &[u8] = &[0x2b, 0x65, 0x70];

#[test]
fn production_store_holds_the_rsa_and_the_ed25519_root() {
    let roots = signal_production_roots().roots;
    assert_eq!(roots.len(), 2);
    for (root, oid) in roots.iter().zip([RSA_ENCRYPTION, ED25519]) {
        assert_eq!(root.subject, roots[0].subject);
        assert!(root.subject_public_key_info.windows(oid.len()).any(|w| w == oid));
    }
}

fn verify_beside_production_roots(ca_alg: &'static SignatureAlgorithm, trust_ca: bool) -> bool {
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name = rcgen::DistinguishedName::new();
    for (kind, value) in [
        (DnType::CountryName, "US"),
        (DnType::StateOrProvinceName, "California"),
        (DnType::LocalityName, "Mountain View"),
        (DnType::OrganizationName, "Signal Messenger, LLC"),
        (DnType::CommonName, "Signal Messenger"),
    ] {
        ca.distinguished_name.push(kind, DnValue::PrintableString(value.try_into().unwrap()));
    }
    let ca_key = KeyPair::generate_for(ca_alg).unwrap();
    let ca = ca.self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate_for(ca_alg).unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &ca, &ca_key)
        .unwrap();

    let mut roots = signal_production_roots();
    if trust_ca {
        roots.add(ca.der().clone()).unwrap();
        assert_eq!(roots.roots[2].subject, roots.roots[0].subject);
    }
    WebPkiServerVerifier::builder(Arc::new(roots))
        .build()
        .unwrap()
        .verify_server_cert(
            leaf.der(),
            &[],
            &ServerName::try_from("localhost").unwrap(),
            &[],
            UnixTime::now(),
        )
        .is_ok()
}

#[test]
fn chains_verify_when_several_roots_share_a_name() {
    for alg in [&PKCS_ED25519, &PKCS_ECDSA_P256_SHA256] {
        assert!(verify_beside_production_roots(alg, true));
        assert!(!verify_beside_production_roots(alg, false));
    }
}
