//! Bounded forwarding buffers and HTTP/2 receive flow-control settings.
use anyhow::{Result, ensure};
use clap::Args;
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Args, Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tuning {
    /// Forwarding buffer bytes per direction per TCP tunnel (1 KiB..1 MiB).
    #[arg(long, default_value_t = 65_536)]
    pub buffer_size: usize,
    /// HTTP/2 receive window per stream, in bytes.
    #[arg(long, default_value_t = 16_777_216)]
    pub h2_stream_window: u32,
    /// HTTP/2 aggregate receive window per connection, in bytes.
    #[arg(long, default_value_t = 33_554_432)]
    pub h2_connection_window: u32,
    /// Maximum received HTTP/2 DATA frame size, in bytes.
    #[arg(long, default_value_t = 65_536)]
    pub h2_max_frame_size: u32,
    /// Estimate receive windows from bandwidth-delay product instead of fixed windows.
    #[arg(long)]
    pub h2_adaptive_window: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            buffer_size: 65_536,
            h2_stream_window: 16_777_216,
            h2_connection_window: 33_554_432,
            h2_max_frame_size: 65_536,
            h2_adaptive_window: false,
        }
    }
}

impl Tuning {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1024..=1_048_576).contains(&self.buffer_size),
            "buffer-size must be between 1024 and 1048576 bytes"
        );
        for window in [self.h2_stream_window, self.h2_connection_window] {
            ensure!(
                (65_535..=0x7fff_ffff).contains(&window),
                "HTTP/2 windows must be between 65535 and 2147483647 bytes"
            );
        }
        ensure!(
            (16_384..=16_777_215).contains(&self.h2_max_frame_size),
            "h2-max-frame-size must be between 16384 and 16777215 bytes"
        );
        Ok(())
    }

    /// Larger buffers reduce syscalls and HTTP/2 upgrade channel allocations.
    /// Tokio forwards available data immediately; it does not wait to fill them.
    pub async fn relay<A, B>(&self, a: &mut A, b: &mut B) -> std::io::Result<(u64, u64)>
    where
        A: AsyncRead + AsyncWrite + Unpin + ?Sized,
        B: AsyncRead + AsyncWrite + Unpin + ?Sized,
    {
        tokio::io::copy_bidirectional_with_sizes(a, b, self.buffer_size, self.buffer_size).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};

    #[test]
    fn reject_invalid_buffer_and_http2_settings() {
        assert!(Tuning::default().validate().is_ok());
        for buffer_size in [0, 1023, 1_048_577] {
            assert!(
                Tuning {
                    buffer_size,
                    ..Tuning::default()
                }
                .validate()
                .is_err()
            );
        }
        for h2_stream_window in [0, 65_534, 0x8000_0000] {
            assert!(
                Tuning {
                    h2_stream_window,
                    ..Tuning::default()
                }
                .validate()
                .is_err()
            );
        }
        for h2_connection_window in [0, 65_534, 0x8000_0000] {
            assert!(
                Tuning {
                    h2_connection_window,
                    ..Tuning::default()
                }
                .validate()
                .is_err()
            );
        }
        for h2_max_frame_size in [0, 16_383, 16_777_216] {
            assert!(
                Tuning {
                    h2_max_frame_size,
                    ..Tuning::default()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn flushes_buffered_output_while_peer_waits_for_reply() {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let (mut app_a, mut relay_a) = tokio::io::duplex(4096);
            let (relay_b, mut app_b) = tokio::io::duplex(4096);
            let mut relay_b = BufWriter::with_capacity(1024, relay_b);
            let relay = tokio::spawn(async move {
                Tuning::default()
                    .relay(&mut relay_a, &mut relay_b)
                    .await
                    .unwrap()
            });
            let peer = tokio::spawn(async move {
                let mut data = [0; 4];
                app_b.read_exact(&mut data).await.unwrap();
                assert_eq!(&data, b"ping");
                app_b.write_all(b"pong").await.unwrap();
                app_b.shutdown().await.unwrap();
                assert_eq!(
                    app_b.read_u8().await.unwrap_err().kind(),
                    std::io::ErrorKind::UnexpectedEof
                );
            });
            app_a.write_all(b"ping").await.unwrap();
            let mut data = [0; 4];
            app_a.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"pong");
            app_a.shutdown().await.unwrap();
            peer.await.unwrap();
            assert_eq!(relay.await.unwrap(), (4, 4));
        })
        .await
        .unwrap();
    }
}
