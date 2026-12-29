use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// A knock is over before the host looks, as with a Unix socket.
#[tokio::test]
async fn words_of_a_side_that_is_gone_already_still_come() {
    let socket = std::env::temp_dir().join(format!("circus-pipe-{}.sock", Uuid::now_v7()));
    let mut listener = listen(&socket).unwrap();
    let long = "x".repeat(10_000);
    let sent = async {
        let mut client = connect(&socket).await.unwrap();
        client.write_all(long.as_bytes()).await.unwrap();
        drop(client);
        // The runtime closes the pipe a moment later.
        sleep(Duration::from_millis(100)).await;
    };
    sent.await;
    let (mut server, ()) = listener.accept().await.unwrap();
    let mut words = String::new();
    server.read_to_string(&mut words).await.unwrap();
    assert_eq!(words, long);
    assert!(server.write_all(b"too late").await.is_err());
    fs::remove_file(socket).unwrap();
}
