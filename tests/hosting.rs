use worth::hosting::bind_address;

#[test]
fn hosting_port_and_explicit_local_address() {
    assert_eq!(bind_address(None, None).unwrap(), "127.0.0.1:3001");
    assert_eq!(bind_address(None, Some("10000")).unwrap(), "0.0.0.0:10000");
    assert_eq!(
        bind_address(Some("127.0.0.1:3301"), Some("10000")).unwrap(),
        "127.0.0.1:3301"
    );
    for invalid in ["", "0", "65536", "-1", "http"] {
        assert!(bind_address(None, Some(invalid)).is_err());
    }
    assert!(bind_address(Some(""), None).is_err());
}
