use cozmo::{
    Error,
    protocol::{OOB_SEQ, SEQUENCE_MODULUS},
    window::*,
};

#[test]
fn receive_orders_and_deduplicates() {
    let mut window = ReceiveWindow::default();
    assert!(window.push(1, "second"));
    assert!(!window.push(1, "duplicate"));
    assert!(!window.push(OOB_SEQ, "reserved"));
    assert!(!window.push(WINDOW_SIZE as u16, "future"));
    assert_eq!(window.pop(), None);
    assert!(window.push(0, "first"));
    assert_eq!(window.pop(), Some("first"));
    assert_eq!(window.pop(), Some("second"));
    assert_eq!(window.last_ack(), 1);
    assert!(!window.push(0, "old"));
}

#[test]
fn send_window_applies_only_valid_cumulative_acks() {
    let mut window = SendWindow::default();
    for n in 0..WINDOW_SIZE {
        assert_eq!(window.push(n).unwrap(), n as u16);
    }
    assert!(matches!(window.push(999), Err(Error::WindowFull)));
    assert_eq!(window.acknowledge(OOB_SEQ), 0);
    assert_eq!(window.acknowledge(SEQUENCE_MODULUS), 0);
    assert_eq!(window.acknowledge(100), 0);
    assert_eq!(window.acknowledge(30), 31);
    assert_eq!(window.acknowledge(1), 0);
    assert_eq!(window.iter().next().unwrap(), (31, &31));
    assert_eq!(window.acknowledge(61), 31);
    assert!(window.is_empty());
}

#[test]
fn both_windows_wrap_without_emitting_reserved_ids() {
    let mut send = SendWindow::default();
    let mut receive = ReceiveWindow::default();
    for i in 0..2 * SEQUENCE_MODULUS as u32 + 3 {
        let seq = send.push(i).unwrap();
        assert_eq!(seq as u32, i % SEQUENCE_MODULUS as u32);
        assert!(receive.push(seq, i));
        assert_eq!(receive.pop(), Some(i));
        assert_eq!(send.acknowledge(seq), 1);
        assert_eq!(receive.last_ack(), seq);
    }
}
