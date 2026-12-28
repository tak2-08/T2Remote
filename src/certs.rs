//! Local certificate authority so the iPhone can use HTTPS on a LAN address.
//!
//! The CA is name-constrained to private addresses: even if its key leaked, it
//! could not be used to impersonate public web sites on a phone that trusts it.

use std::{error::Error, fs, net::Ipv4Addr, path::Path};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, SanType,
};
use time::{Duration, OffsetDateTime};

pub struct Certs {
    /// CA certificate (DER), downloaded by the phone.
    pub ca_der: Vec<u8>,
    /// SHA-256 of the CA, shown on both screens for comparison.
    pub ca_fingerprint: String,
    pub leaf_pem: String,
    pub leaf_key_pem: String,
}

fn ca_params(name: &str) -> CertificateParams {
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, name);
    dn.push(DnType::OrganizationName, "T2Remote");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ip = |a: [u8; 4], len: u8| {
        GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(Ipv4Addr::from(a).into(), len))
    };
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![
            ip([10, 0, 0, 0], 8),
            ip([172, 16, 0, 0], 12),
            ip([192, 168, 0, 0], 16),
            ip([100, 64, 0, 0], 10),
            ip([127, 0, 0, 0], 8),
            GeneralSubtree::DnsName("local".into()),
            GeneralSubtree::DnsName("localhost".into()),
        ],
        excluded_subtrees: vec![],
    });
    let now = OffsetDateTime::now_utc();
    p.not_before = now - Duration::days(1);
    p.not_after = now + Duration::days(3650);
    p
}

/// Loads the CA from `dir` (creating it on first run) and issues a fresh
/// server certificate for `ip`.
pub fn load_or_create(dir: &Path, ip: Ipv4Addr) -> Result<Certs, Box<dyn Error>> {
    let key_path = dir.join("ca-key.pem");
    let der_path = dir.join("ca.der");
    let name_path = dir.join("ca-name.txt");

    let (ca_key, ca_der, name) = if key_path.exists() && der_path.exists() && name_path.exists() {
        let key = KeyPair::from_pem(&fs::read_to_string(&key_path)?)?;
        (key, fs::read(&der_path)?, fs::read_to_string(&name_path)?)
    } else {
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
        let name = format!("T2Remote CA ({host})");
        let key = KeyPair::generate()?;
        let cert = ca_params(&name).self_signed(&key)?;
        fs::write(&key_path, key.serialize_pem())?;
        fs::write(&der_path, cert.der())?;
        fs::write(&name_path, &name)?;
        let der = cert.der().to_vec();
        (key, der, name)
    };

    let issuer = Issuer::new(ca_params(&name), ca_key);
    let leaf_key = KeyPair::generate()?;
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    // Not the IP: some verifiers treat a host-like common name as a DNS name
    // and reject it under the CA's name constraints.
    dn.push(DnType::CommonName, "T2Remote server");
    p.distinguished_name = dn;
    p.subject_alt_names = vec![SanType::IpAddress(ip.into())];
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    p.use_authority_key_identifier_extension = true;
    let now = OffsetDateTime::now_utc();
    p.not_before = now - Duration::days(1);
    // Apple rejects server certificates with long lifetimes.
    p.not_after = now + Duration::days(397);
    let leaf = p.signed_by(&leaf_key, &issuer)?;

    let fingerprint = ring::digest::digest(&ring::digest::SHA256, &ca_der)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");

    Ok(Certs {
        ca_der,
        ca_fingerprint: fingerprint,
        leaf_pem: leaf.pem(),
        leaf_key_pem: leaf_key.serialize_pem(),
    })
}
