use super::*;

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        hex(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha256(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn hmac_matches_rfc4231() {
    assert_eq!(
        hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    let key = [0x0b; 20];
    assert_eq!(
        hex(&hmac_sha256(&key, b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
}

#[test]
fn a_clean_record_carries_its_seal() {
    let key = [7u8; KEY_LEN];
    let record = br#"{"days":[]}"#;
    let seal = Seal::make(&key, 3, 1_700_000_000_000, record);
    assert_eq!(seal.check(&key, record), Verdict::Sealed);
}

#[test]
fn one_changed_byte_breaks_the_seal() {
    let key = [7u8; KEY_LEN];
    let record = br#"{"days":[]}"#;
    let seal = Seal::make(&key, 3, 1_700_000_000_000, record);
    assert_eq!(seal.check(&key, br#"{"days":[1]}"#), Verdict::Modified);
}

#[test]
fn a_seal_from_another_key_is_modified() {
    let seal = Seal::make(&[7u8; KEY_LEN], 1, 10, b"record");
    assert_eq!(seal.check(&[8u8; KEY_LEN], b"record"), Verdict::Modified);
}

#[test]
fn an_unknown_seal_version_is_unreadable() {
    let key = [7u8; KEY_LEN];
    let mut seal = Seal::make(&key, 1, 10, b"record");
    seal.version = 99;
    assert_eq!(seal.check(&key, b"record"), Verdict::Unreadable);
}

#[test]
fn hex_round_trips() {
    let bytes: Vec<u8> = (0..=255).collect();
    assert_eq!(unhex(&hex(&bytes)).unwrap(), bytes);
    assert!(unhex("abc").is_none());
    assert!(unhex("zz").is_none());
}
