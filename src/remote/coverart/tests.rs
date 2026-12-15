use super::*;

#[test]
fn the_production_policy_is_https_and_archive_only() {
    let coverart = CoverArtArchive::production();
    assert!(!coverart.policy.allow_http);
    assert_eq!(coverart.policy.addresses, AddressPolicy::Public);
    assert_eq!(coverart.policy.allowed_hosts, Some(COVER_HOSTS));
}
