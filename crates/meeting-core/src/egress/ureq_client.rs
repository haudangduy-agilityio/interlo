//! Private ureq transport configuration. The real transport is kept behind
//! `egress::real_client` so callers cannot bypass the guard.

use super::{FetchError, FetchRequest, FetchResponse, HttpFetch, Permit};
use std::time::Duration;

pub(crate) struct UreqFetch(ureq::Agent);

impl UreqFetch {
    pub(crate) fn new() -> Self {
        Self(ureq::Agent::new_with_config(client_config()))
    }
}

fn client_config() -> ureq::config::Config {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .max_idle_connections(0)
        .user_agent("Interlo")
        .accept_encoding("identity")
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_send_request(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .timeout_global(None)
        .timeout_per_call(None)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
}

fn request_builder(
    agent: &ureq::Agent,
    url: &str,
) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    agent
        .get(url)
        .header("User-Agent", "Interlo")
        .header("Accept-Encoding", "identity")
}

fn map_error(error: ureq::Error) -> FetchError {
    match error {
        ureq::Error::Timeout(_) => FetchError::Timeout,
        _ => FetchError::Connection,
    }
}

impl HttpFetch for UreqFetch {
    fn get<'a>(
        &'a self,
        _permit: &Permit,
        request: &FetchRequest,
    ) -> Result<FetchResponse<'a>, FetchError> {
        let response = request_builder(&self.0, &request.url)
            .call()
            .map_err(map_error)?;
        let status = response.status().as_u16();
        let headers = response.headers();
        let location = headers
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let content_encoding = headers
            .get("content-encoding")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        Ok(FetchResponse {
            status,
            location,
            content_encoding,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::{Arc, Mutex};
    use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::time::Duration as TransportDuration;
    use ureq::unversioned::transport::{
        Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
    };
    #[test]
    fn the_real_client_has_the_fixed_settings() {
        let configured = client_config();
        assert_eq!(header_value(configured.user_agent()), Some("Interlo"));
        assert_eq!(header_value(configured.accept_encoding()), Some("identity"));
        assert_eq!(configured.max_redirects(), 0);
        assert!(configured.proxy().is_none());
        assert_eq!(configured.max_idle_connections(), 0);
        assert!(!configured.http_status_as_error());
        assert!(configured.https_only());
        assert_eq!(
            configured.tls_config().provider(),
            ureq::tls::TlsProvider::NativeTls
        );
        assert!(matches!(
            configured.tls_config().root_certs(),
            ureq::tls::RootCerts::PlatformVerifier
        ));
        let timeouts = configured.timeouts();
        assert_eq!(timeouts.resolve, Some(Duration::from_secs(10)));
        assert_eq!(timeouts.connect, Some(Duration::from_secs(10)));
        assert_eq!(timeouts.send_request, Some(Duration::from_secs(30)));
        assert_eq!(timeouts.recv_response, Some(Duration::from_secs(30)));
        assert_eq!(timeouts.recv_body, None);
        assert_eq!(configured.timeout_per_read(), Some(Duration::from_secs(30)));
        assert_eq!(timeouts.global, None);
        assert_eq!(timeouts.per_call, None);
        let agent = ureq::Agent::new_with_config(configured);
        let request = request_builder(&agent, "https://model.invalid/file");
        let headers = request.headers_ref().unwrap();
        assert_eq!(headers.get("user-agent").unwrap(), "Interlo");
        assert_eq!(headers.get("accept-encoding").unwrap(), "identity");
        assert!(headers.get("cookie").is_none());
        assert!(headers.get("authorization").is_none());
        assert!(headers.get("referer").is_none());
    }

    #[test]
    fn certificate_errors_map_to_a_connection_failure() {
        assert_eq!(
            map_error(ureq::Error::Tls("certificate verification failed")),
            FetchError::Connection
        );
    }

    #[derive(Default)]
    struct TimeoutRecords {
        writes: Vec<NextTimeout>,
        headers: Vec<NextTimeout>,
        body: Vec<NextTimeout>,
        reads: usize,
    }

    struct MemoryConnector(Arc<Mutex<TimeoutRecords>>);

    impl fmt::Debug for MemoryConnector {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("MemoryConnector").finish()
        }
    }

    impl Connector for MemoryConnector {
        type Out = MemoryTransport;

        fn connect(
            &self,
            _: &ConnectionDetails,
            _: Option<()>,
        ) -> Result<Option<Self::Out>, ureq::Error> {
            Ok(Some(MemoryTransport {
                buffers: LazyBuffers::new(4096, 4096),
                records: self.0.clone(),
            }))
        }
    }

    #[derive(Debug)]
    struct MemoryResolver;

    impl Resolver for MemoryResolver {
        fn resolve(
            &self,
            _: &ureq::http::Uri,
            _: &ureq::config::Config,
            _: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let mut addresses = ResolvedSocketAddrs::from_fn(|_| {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
            });
            addresses.push(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
                443,
            ));
            Ok(addresses)
        }
    }

    struct MemoryTransport {
        buffers: LazyBuffers,
        records: Arc<Mutex<TimeoutRecords>>,
    }

    impl fmt::Debug for MemoryTransport {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("MemoryTransport").finish()
        }
    }

    impl Transport for MemoryTransport {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(&mut self, _: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
            self.records
                .lock()
                .unwrap()
                .writes
                .push(timeout.for_write());
            Ok(())
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            let mut records = self.records.lock().unwrap();
            let timeout = timeout.for_read();
            let response: &[u8] = match records.reads {
                0 => {
                    records.headers.push(timeout);
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n"
                }
                1 => {
                    records.body.push(timeout);
                    b"data"
                }
                _ => return Ok(false),
            };
            records.reads += 1;
            self.buffers.input_append_buf()[..response.len()].copy_from_slice(response);
            self.buffers.input_appended(response.len());
            Ok(true)
        }

        fn is_open(&mut self) -> bool {
            true
        }

        // The client accepts only https, so the transport must report TLS.
        fn is_tls(&self) -> bool {
            true
        }
    }

    #[test]
    fn send_and_response_phases_have_a_total_limit_and_the_body_does_not() {
        let records = Arc::new(Mutex::new(TimeoutRecords::default()));
        let agent = ureq::Agent::with_parts(
            client_config(),
            MemoryConnector(records.clone()),
            MemoryResolver,
        );
        let response = request_builder(&agent, "https://model.invalid/file")
            .call()
            .unwrap();
        let body = response.into_body().read_to_vec().unwrap();
        assert_eq!(body, b"data");

        let records = records.lock().unwrap();
        assert!(!records.writes.is_empty());
        assert!(!records.headers.is_empty());
        assert!(!records.body.is_empty());
        let seconds = |value| TransportDuration::from(Duration::from_secs(value));
        let total_limit = seconds(30);
        for timeout in &records.writes {
            assert_eq!(timeout.reason, ureq::Timeout::SendRequest);
            assert!(timeout.after <= total_limit);
            assert!(timeout.after > seconds(25));
        }
        for timeout in &records.headers {
            assert_eq!(timeout.reason, ureq::Timeout::RecvResponse);
            assert!(timeout.after <= total_limit);
            assert!(timeout.after > seconds(25));
        }
        for timeout in &records.body {
            assert_eq!(timeout.reason, ureq::Timeout::PerRead);
            assert_eq!(timeout.after, total_limit);
        }
    }

    fn header_value(value: &ureq::config::AutoHeaderValue) -> Option<&str> {
        match value {
            ureq::config::AutoHeaderValue::Provided(value) => Some(value.as_str()),
            ureq::config::AutoHeaderValue::None | ureq::config::AutoHeaderValue::Default => None,
        }
    }
}
