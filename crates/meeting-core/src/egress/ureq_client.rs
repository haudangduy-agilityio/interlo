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

    fn header_value(value: &ureq::config::AutoHeaderValue) -> Option<&str> {
        match value {
            ureq::config::AutoHeaderValue::Provided(value) => Some(value.as_str()),
            ureq::config::AutoHeaderValue::None | ureq::config::AutoHeaderValue::Default => None,
        }
    }
}
