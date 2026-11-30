use super::*;

#[test]
fn test_now_ms_advances() {
    let t1 = now_ms();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let t2 = now_ms();
    assert!(t2 >= t1);
}

#[test]
fn test_now_ms_greater_than_zero() {
    assert!(now_ms() > 0);
}
