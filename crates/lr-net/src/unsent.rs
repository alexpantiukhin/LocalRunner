use socket2::SockRef;
use std::io;
use tokio::net::TcpStream;

#[cfg(any(target_os = "linux", target_os = "android"))]
const UNSENT_BYTES: u32 = 16 * 1024;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SEND_BUFFER_BYTES: usize = 32 * 1024;

/// Keeps the kernel from taking much more than the link carries: what the kernel already holds
/// can no longer be overtaken by an urgent frame. Linux limits the unsent bytes only
/// (`TCP_NOTSENT_LOWAT`), other systems the whole send buffer.
pub(crate) fn bound_unsent(stream: &TcpStream) -> io::Result<()> {
    let socket = SockRef::from(stream);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return socket.set_tcp_notsent_lowat(UNSENT_BYTES);
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    return socket.set_send_buffer_size(SEND_BUFFER_BYTES);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn the_kernel_holds_little_unsent_data() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        bound_unsent(&stream).unwrap();
        let socket = SockRef::from(&stream);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert_eq!(socket.tcp_notsent_lowat().unwrap(), UNSENT_BYTES);
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        assert_eq!(socket.send_buffer_size().unwrap(), SEND_BUFFER_BYTES);
    }
}
