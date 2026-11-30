#[cfg(test)]
macro_rules! define_ipc_frame_tests {
    () => {
        #[test]
        fn frames_reject_oversize_truncation_and_zero() {
            for len in [0, FRAME_LIMIT + 1] {
                assert!(read_frame(&mut &(len as u32).to_be_bytes()[..]).is_err());
            }
            assert!(read_frame(&mut &[0, 0, 0, 2, b'{'][..]).is_err());
        }

        #[test]
        fn frames_roundtrip_unicode() {
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &"¿日本語 🦀?").unwrap();
            let frame = read_frame(&mut bytes.as_slice()).unwrap();
            assert_eq!(
                serde_json::from_slice::<String>(&frame).unwrap(),
                "¿日本語 🦀?"
            );
        }
    };
}
#[cfg(test)]
pub(crate) use define_ipc_frame_tests;
