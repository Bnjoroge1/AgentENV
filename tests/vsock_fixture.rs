//! The Firecracker vsock muxer fixture is also consumed from `tests/`, where
//! crate-private modules are unreachable. Include it by path and exercise both
//! directions once so the shared fixture cannot silently rot.

#[path = "../src/sandbox/vsock/fixture.rs"]
mod fixture;

use std::time::Duration;

use fixture::FakeMuxer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn connect_host_to_guest(uds: &std::path::Path, port: u32) -> tokio::net::UnixStream {
    let mut stream = tokio::net::UnixStream::connect(uds).await.unwrap();
    stream
        .write_all(format!("CONNECT {port}\n").as_bytes())
        .await
        .unwrap();
    let mut ack = Vec::new();
    loop {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await.unwrap();
        if byte[0] == b'\n' {
            break;
        }
        ack.push(byte[0]);
    }
    let ack = String::from_utf8(ack).unwrap();
    assert!(ack.starts_with("OK "), "unexpected ack: {ack:?}");
    stream
}

#[tokio::test]
async fn fixture_emulates_both_vsock_directions() {
    let dir = tempfile::tempdir().unwrap();
    let muxer = FakeMuxer::new(dir.path()).unwrap();

    // Host -> guest: CONNECT/OK then a raw stream to the guest listener.
    let guest = muxer.guest_listen(5004).unwrap();
    let mut host = connect_host_to_guest(&muxer.uds_path(), 5004).await;
    let mut guest_side = guest.accept().await.unwrap();
    guest_side.write_all(b"from-guest").await.unwrap();
    let mut greeting = [0_u8; 10];
    host.read_exact(&mut greeting).await.unwrap();
    assert_eq!(&greeting, b"from-guest");

    // Guest -> host: the guest dials CID 2 port 5000, which appears at the
    // service socket Firecracker derives from the device path.
    let listener = tokio::net::UnixListener::bind(fixture::service_path(&muxer.uds_path(), 5000))
        .unwrap();
    let mut guest_client = muxer.guest_dial(5000).await.unwrap();
    let (mut host_service, _) = listener.accept().await.unwrap();
    guest_client.write_all(b"from-guest-2").await.unwrap();
    let mut request = [0_u8; 12];
    host_service.read_exact(&mut request).await.unwrap();
    assert_eq!(&request, b"from-guest-2");

    // Snapshot reset drops in-flight streams but keeps the listener usable.
    muxer.reset_all();
    let mut byte = [0_u8; 1];
    match host.read(&mut byte).await {
        Ok(0) => {}
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
        Ok(read) => panic!("reset stream still delivered {read} bytes"),
    }
    let mut second = connect_host_to_guest(&muxer.uds_path(), 5004).await;
    let mut second_guest = tokio::time::timeout(Duration::from_secs(2), guest.accept())
        .await
        .expect("guest listener did not survive reset")
        .unwrap();
    second_guest.write_all(b"ok").await.unwrap();
    let mut check = [0_u8; 2];
    second.read_exact(&mut check).await.unwrap();
    assert_eq!(&check, b"ok");
}
