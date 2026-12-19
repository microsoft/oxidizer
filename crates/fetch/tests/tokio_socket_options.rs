// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Operating-system verification for Tokio socket options.

use fetch::options::SocketOptions;
use fetch::tokio::connect_tcp_for_private_test;

#[cfg_attr(
    miri,
    ignore = "native TCP socket option calls are unavailable in Miri; native Windows tests cover connected sockets"
)]
#[tokio::test]
async fn connected_socket_preserves_nodelay_and_accepts_all_options() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());

    for nodelay in [false, true] {
        let options = SocketOptions::default()
            .receive_buffer_size(64 * 1024)
            .send_buffer_size(64 * 1024)
            .no_delay(nodelay);
        let socket = connect_tcp_for_private_test(options, &endpoint).await.unwrap();

        assert_eq!(socket.nodelay().unwrap(), nodelay);
    }
}
