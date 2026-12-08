//! Bounded dual-stack TCP dialing; callers retain their existing setup deadline.
use std::{future::Future, io, net::SocketAddr, time::Duration};

use tokio::net::{TcpStream, ToSocketAddrs, lookup_host};

// WS probing and HTTP fallback may each open several sockets within a short
// shared deadline. Start the alternate family quickly without racing every IP.
const FALLBACK_DELAY: Duration = Duration::from_millis(50);

pub(crate) async fn tcp(address: impl ToSocketAddrs) -> io::Result<TcpStream> {
    connect_addresses(lookup_host(address).await?, TcpStream::connect).await
}

async fn connect_family<T, F, Fut>(addresses: Vec<SocketAddr>, connect: &F) -> io::Result<T>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = io::Result<T>>,
{
    let mut last_error = None;
    for address in addresses {
        match connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "no resolved TCP addresses")
    }))
}

async fn connect_addresses<T, F, Fut>(
    addresses: impl IntoIterator<Item = SocketAddr>,
    connect: F,
) -> io::Result<T>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = io::Result<T>>,
{
    let addresses: Vec<_> = addresses.into_iter().collect();
    let Some(first) = addresses.first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no resolved TCP addresses",
        ));
    };
    // Preserve resolver preference and address order within each family. A slow
    // IPv6 refusal must not prevent a working IPv4 endpoint from being tried.
    let (preferred, fallback): (Vec<_>, Vec<_>) = addresses
        .iter()
        .copied()
        .partition(|address| address.is_ipv6() == first.is_ipv6());
    let preferred = connect_family(preferred, &connect);
    tokio::pin!(preferred);
    if fallback.is_empty() {
        return preferred.await;
    }
    tokio::select! {
        biased;
        result = &mut preferred => {
            return match result {
                Ok(stream) => Ok(stream),
                Err(_) => connect_family(fallback, &connect).await,
            };
        }
        _ = tokio::time::sleep(FALLBACK_DELAY) => {},
    }
    let fallback = connect_family(fallback, &connect);
    tokio::pin!(fallback);
    // There is at most one attempt per family. No detached task survives a
    // winner or cancellation, so losing sockets close within the caller's timeout.
    tokio::select! {
        result = &mut preferred => match result {
            Ok(stream) => Ok(stream),
            Err(_) => fallback.await,
        },
        result = &mut fallback => match result {
            Ok(stream) => Ok(stream),
            Err(_) => preferred.await,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{sync::oneshot, time::timeout};

    struct Active(Arc<AtomicUsize>);
    impl Active {
        fn new(count: Arc<AtomicUsize>) -> Self {
            count.fetch_add(1, Ordering::SeqCst);
            Self(count)
        }
    }
    impl Drop for Active {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn refused() -> io::Error {
        io::Error::from(io::ErrorKind::ConnectionRefused)
    }

    #[tokio::test]
    async fn delayed_family_fallback_is_bounded_and_cancels_losing_attempts() {
        let ipv6 = "[::1]:10001".parse().unwrap();
        let ipv6_next = "[::1]:10002".parse().unwrap();
        let ipv4 = "127.0.0.1:10001".parse().unwrap();
        let ipv4_next = "127.0.0.1:10002".parse().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let (sender, mut attempts) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn({
            let active = active.clone();
            async move {
                connect_addresses([ipv6, ipv6_next, ipv4, ipv4_next], move |address| {
                    let active = active.clone();
                    let sender = sender.clone();
                    async move {
                        let _active = Active::new(active);
                        let (complete, pending) = oneshot::channel::<io::Result<SocketAddr>>();
                        sender.send((address, complete)).unwrap();
                        pending.await.unwrap()
                    }
                })
                .await
            }
        });
        let (first, refuse_first) = timeout(Duration::from_secs(2), attempts.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, ipv6);
        let (second, succeed_second) = timeout(Duration::from_secs(2), attempts.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second, ipv4);
        assert_eq!(active.load(Ordering::SeqCst), 2);
        assert!(
            timeout(Duration::from_millis(30), attempts.recv())
                .await
                .is_err()
        );
        refuse_first.send(Err(refused())).unwrap();
        let (third, cancelled) = timeout(Duration::from_secs(2), attempts.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(third, ipv6_next);
        assert_eq!(active.load(Ordering::SeqCst), 2);
        succeed_second.send(Ok(ipv4)).unwrap();
        assert_eq!(task.await.unwrap().unwrap(), ipv4);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(cancelled.is_closed());
        assert!(attempts.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_immediate_family_failure_does_not_wait_for_fallback_delay() {
        let ipv4 = "127.0.0.1:10001".parse().unwrap();
        let ipv6 = "[::1]:10001".parse().unwrap();
        let connecting = connect_addresses([ipv4, ipv6], |address| async move {
            if address == ipv4 {
                Err(refused())
            } else {
                Ok(address)
            }
        });
        futures_util::pin_mut!(connecting);
        let std::task::Poll::Ready(result) = futures_util::poll!(connecting) else {
            panic!("an immediate refusal must start the other family immediately");
        };
        assert_eq!(result.unwrap(), ipv6);
    }

    #[tokio::test]
    async fn cancellation_drops_both_pending_attempts() {
        let active = Arc::new(AtomicUsize::new(0));
        let (sender, mut attempts) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn({
            let active = active.clone();
            async move {
                connect_addresses(
                    [
                        "[::1]:10001".parse().unwrap(),
                        "127.0.0.1:10001".parse().unwrap(),
                    ],
                    move |_| {
                        let active = active.clone();
                        let sender = sender.clone();
                        async move {
                            let _active = Active::new(active);
                            sender.send(()).unwrap();
                            std::future::pending::<io::Result<TcpStream>>().await
                        }
                    },
                )
                .await
            }
        });
        for _ in 0..2 {
            timeout(Duration::from_secs(2), attempts.recv())
                .await
                .unwrap()
                .unwrap();
        }
        assert_eq!(active.load(Ordering::SeqCst), 2);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn all_failed_or_empty_resolutions_return_errors() {
        let addresses = [
            "[::1]:10001".parse().unwrap(),
            "127.0.0.1:10001".parse().unwrap(),
        ];
        let error = connect_addresses(addresses, |_| async { Err::<(), _>(refused()) })
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        let error = connect_addresses([], |_| async { Ok(()) })
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
