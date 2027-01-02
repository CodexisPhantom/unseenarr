//! The one HTTP client for every user-entered URL (docs/11-security.md,
//! "Outbound URL check").
//!
//! Private ranges stay open on purpose: indexers and download clients are
//! usually on the local network. Link-local, unspecified, broadcast and
//! multicast addresses are refused, which closes the cloud metadata address.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Proxy as ReqwestProxy, RequestBuilder, Url};
use tokio::sync::Mutex as AsyncMutex;

const MAX_REDIRECTS: usize = 5;
/// The largest response body accepted from an outbound request or an
/// in-process API call.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// A minimum delay between requests that share it (docs/08-integrations.md).
/// Clones share the time of the previous request, so an indexer's caps call,
/// search and RSS calls are spaced even when they run from separate tasks.
#[derive(Clone, Default)]
pub struct RequestPacer {
    last: Arc<AsyncMutex<Option<Instant>>>,
}

impl RequestPacer {
    /// Waits until `delay` has passed since the previous call, then marks
    /// this call. The lock is held while sleeping so concurrent callers queue
    /// up and stay spaced instead of waking together. A zero delay is a no-op.
    pub async fn wait(&self, delay: Duration) {
        if delay.is_zero() {
            return;
        }
        let mut last = self.last.lock().await;
        if let Some(wait) = last.and_then(|at| delay.checked_sub(at.elapsed())) {
            tokio::time::sleep(wait).await;
        }
        *last = Some(Instant::now());
    }
}

fn now_utc() -> DateTime<Utc> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        });
    DateTime::from_timestamp(secs, 0).unwrap_or(DateTime::UNIX_EPOCH)
}

/// Parses the HTTP `Retry-After` forms: delta-seconds or an HTTP date.
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    retry_after_value(value, now_utc())
}

fn retry_after_value(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let retry_at = DateTime::parse_from_rfc2822(value)
        .ok()?
        .with_timezone(&Utc);
    let seconds = retry_at.signed_duration_since(now).num_seconds().max(0);
    Some(Duration::from_secs(u64::try_from(seconds).unwrap_or(0)))
}

/// Why a URL was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum UrlError {
    Invalid,
    Scheme,
    Address,
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "not a valid URL",
            Self::Scheme => "only http and https URLs are allowed",
            Self::Address => "this address is not allowed",
        })
    }
}

impl Error for UrlError {}

/// True for the addresses the server never calls.
pub fn is_blocked(ip: IpAddr) -> bool {
    // `::ffff:169.254.169.254` is the metadata address in IPv6 clothing.
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast()
        }
        IpAddr::V6(ip) => ip.is_unicast_link_local() || ip.is_unspecified() || ip.is_multicast(),
    }
}

/// Checks the text of a URL: scheme and, for a literal IP, the address. A
/// host name is checked after resolution, in [`GuardedResolver`].
pub fn check_url(url: &Url) -> Result<(), UrlError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UrlError::Scheme);
    }
    match url.host() {
        None => Err(UrlError::Invalid),
        Some(url::Host::Ipv4(ip)) if is_blocked(ip.into()) => Err(UrlError::Address),
        Some(url::Host::Ipv6(ip)) if is_blocked(ip.into()) => Err(UrlError::Address),
        Some(_) => Ok(()),
    }
}

/// [`check_url`] for the text a user typed.
pub fn check_url_text(text: &str) -> Result<(), UrlError> {
    check_url(&Url::parse(text).map_err(|_| UrlError::Invalid)?)
}

/// Refuses when one address of `addrs` is blocked. For a forwarded URL
/// one blocked address is enough, because the service that fetches the URL
/// picks the address itself.
fn refuse_if_any_blocked(addrs: &[SocketAddr]) -> Result<(), UrlError> {
    if addrs.iter().any(|addr| is_blocked(addr.ip())) {
        Err(UrlError::Address)
    } else {
        Ok(())
    }
}

/// Checks a URL that another service will fetch itself (docs/08, docs/11):
/// the NZB link SABnzbd opens for `addurl`, or an http torrent URL
/// qBittorrent fetches itself. The scheme and literal address checks
/// always run. A domain name is also resolved here, and one blocked
/// address refuses the URL. When the name does not resolve here the URL
/// passes, and the fetching service resolves it its own way, as it does
/// for a proxied target. A name that rebinds between this check and that
/// fetch cannot be stopped from here.
///
/// Only the first URL is checked. The fetching service follows redirects
/// itself, so it can be redirected from a public host to a blocked
/// address after this check has passed, and this check never sees the
/// redirect target. Unseenarr cannot prevent that. Running the download
/// client on a network that cannot reach internal addresses removes the
/// risk.
pub async fn check_forwarded_url(text: &str) -> Result<Url, UrlError> {
    check_forwarded_url_with(text, |host, port| async move {
        tokio::net::lookup_host((host, port))
            .await
            .map(|found| found.collect())
    })
    .await
}

/// The worked part of [`check_forwarded_url`], with the resolver passed in
/// so a test can resolve a name to a blocked address without DNS. When
/// resolution fails, the URL passes, as in [`check_forwarded_url`].
async fn check_forwarded_url_with<F, Fut>(text: &str, resolve: F) -> Result<Url, UrlError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let url = Url::parse(text).map_err(|_| UrlError::Invalid)?;
    check_url(&url)?;
    if let Some(url::Host::Domain(host)) = url.host() {
        let host = host.to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        if let Ok(addrs) = resolve(host, port).await {
            refuse_if_any_blocked(&addrs)?;
        }
    }
    Ok(url)
}

/// Resolves a name with the system resolver and drops blocked addresses, so
/// a DNS name cannot point at one. Nothing left means the connection fails.
struct GuardedResolver;

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let allowed = allowed_addresses(found)?;
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

fn allowed_addresses(found: impl Iterator<Item = SocketAddr>) -> Result<Vec<SocketAddr>, UrlError> {
    let allowed: Vec<_> = found.filter(|a| !is_blocked(a.ip())).collect();
    if allowed.is_empty() {
        Err(UrlError::Address)
    } else {
        Ok(allowed)
    }
}

/// True when a redirect cannot expose credentials: it keeps the origin, or
/// upgrades the same host from HTTP to HTTPS on the default ports.
fn keeps_credentials_safe(from: &Url, to: &Url) -> bool {
    let same_port = from.port_or_known_default() == to.port_or_known_default();
    let upgrade = from.scheme() == "http"
        && to.scheme() == "https"
        && from.port_or_known_default() == Some(80)
        && to.port_or_known_default() == Some(443);
    from.host() == to.host() && ((from.scheme() == to.scheme() && same_port) || upgrade)
}

/// Follows a redirect only within the same origin, or from HTTP to HTTPS on
/// the same host, and at most [`MAX_REDIRECTS`] times.
fn redirect_policy() -> Policy {
    Policy::custom(|attempt| {
        let safe = attempt
            .previous()
            .last()
            .is_some_and(|from| keeps_credentials_safe(from, attempt.url()));
        if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if !safe || check_url(attempt.url()).is_err() {
            attempt.stop()
        } else {
            attempt.follow()
        }
    })
}

/// Redirect policy for release-file downloads. Indexers such as Prowlarr and
/// Jackett redirect a download to the tracker or a CDN on another host, so a
/// hop may change host, but every hop still passes [`check_url`], keeps the
/// client's resolved-address guard, refuses an HTTPS to HTTP downgrade, stops
/// after [`MAX_REDIRECTS`] redirects, and returns a non-http(s) Location such
/// as a magnet link to the caller instead of following it.
fn download_redirect_policy() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let Some(previous) = attempt.previous().last() else {
            return attempt.stop();
        };
        let next = attempt.url();
        if !matches!(next.scheme(), "http" | "https") {
            return attempt.stop();
        }
        if previous.scheme() == "https" && next.scheme() != "https" {
            return attempt.stop();
        }
        if check_url(next).is_err() {
            return attempt.stop();
        }
        attempt.follow()
    })
}

/// True for a host that is on the local network: a private, loopback or
/// link-local address, `localhost`, a name without a dot (a container name)
/// and the usual local suffixes.
fn is_local(host: url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        // `::ffff:192.168.1.10` is a private address in IPv6 clothing.
        url::Host::Ipv6(ip) => match ip.to_canonical() {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip.is_unicast_link_local()
                    || (ip.segments()[0] & 0xfe00) == 0xfc00
            }
        },
        url::Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            !name.contains('.')
                || [".local", ".lan", ".internal", ".home.arpa"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
    }
}

/// Why a proxy URL was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum ProxyError {
    Invalid,
    Scheme,
    Address,
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "not a valid proxy URL",
            Self::Scheme => "the scheme must be http, https, socks4, socks5 or socks5h",
            Self::Address => "this address is not allowed",
        })
    }
}

impl Error for ProxyError {}

/// A proxy for the traffic of indexers (docs/08-integrations.md).
#[derive(Clone)]
pub struct Proxy {
    url: Url,
    bypass_local: bool,
}

impl Proxy {
    /// `http://host:port`, `https://...`, `socks4://...`, `socks5://...` or
    /// `socks5h://...`, with optional `user:password@`. SOCKS5 always lets the
    /// proxy resolve names, so the local resolver does not see the indexer's
    /// name. SOCKS4 resolves the target name locally.
    pub fn parse(text: &str, bypass_local: bool) -> Result<Self, ProxyError> {
        let mut url = Url::parse(text.trim()).map_err(|_| ProxyError::Invalid)?;
        match url.scheme() {
            "http" | "https" | "socks4" | "socks5h" => {}
            "socks5" => url
                .set_scheme("socks5h")
                .map_err(|()| ProxyError::Invalid)?,
            _ => return Err(ProxyError::Scheme),
        }
        match url.host() {
            None => return Err(ProxyError::Invalid),
            Some(url::Host::Ipv4(ip)) if is_blocked(ip.into()) => return Err(ProxyError::Address),
            Some(url::Host::Ipv6(ip)) if is_blocked(ip.into()) => return Err(ProxyError::Address),
            Some(_) => {}
        }
        Ok(Self { url, bypass_local })
    }

    /// The address without credentials, for display: `socks5h://host:1080`.
    pub fn display(&self) -> String {
        let mut url = self.url.clone();
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.as_str().trim_end_matches('/').to_owned()
    }

    pub fn has_credentials(&self) -> bool {
        !self.url.username().is_empty() || self.url.password().is_some()
    }

    fn to_reqwest(&self) -> ReqwestProxy {
        let proxy = self.url.clone();
        let bypass_local = self.bypass_local;
        ReqwestProxy::custom(move |target| {
            if bypass_local && target.host().is_some_and(is_local) {
                None
            } else {
                Some(proxy.clone())
            }
        })
    }
}

/// Never shows the credentials.
impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Proxy({})", self.display())
    }
}

/// A `reqwest` client that applies the outbound URL check to every request.
#[derive(Clone)]
pub struct OutboundClient {
    client: Client,
    streaming: Client,
    download: Client,
    manual: Client,
}

impl OutboundClient {
    /// 10 s to connect, 30 s in total (docs/08-integrations.md).
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::build(None, Some(Duration::from_secs(30)))
    }

    /// The same client, with every request that is not local (when the proxy
    /// bypasses local addresses) sent through `proxy`. The check on the URL of
    /// the request still runs; a name is resolved by the proxy, so the
    /// address check on resolved names does not apply to the target.
    pub fn with_proxy(proxy: &Proxy) -> Result<Self, reqwest::Error> {
        Self::build(Some(proxy), Some(Duration::from_secs(30)))
    }

    fn build(
        proxy: Option<&Proxy>,
        total_timeout: Option<Duration>,
    ) -> Result<Self, reqwest::Error> {
        let builder = |policy: Policy, timeout: Option<Duration>, referer: bool| {
            let mut builder = Client::builder()
                // No system proxy: `HTTP_PROXY` and the other proxy variables are
                // ignored, so the only proxy an indexer can use is the one in
                // settings and a plain client never goes through one by surprise.
                .no_proxy()
                .dns_resolver(Arc::new(GuardedResolver))
                .redirect(policy)
                .connect_timeout(Duration::from_secs(10));
            if !referer {
                builder = builder.referer(false);
            }
            if let Some(proxy) = proxy {
                builder = builder.proxy(proxy.to_reqwest());
            }
            if let Some(timeout) = timeout {
                builder = builder.timeout(timeout);
            }
            builder.build()
        };
        Ok(Self {
            client: builder(redirect_policy(), total_timeout, true)?,
            streaming: builder(redirect_policy(), None, true)?,
            // Downloads carry the indexer's URL key in the query string, so
            // never let reqwest put the previous URL in a Referer header on a
            // redirect to another host, and never keep cookies.
            download: builder(download_redirect_policy(), total_timeout, false)?,
            // Callers that validate each redirect hop themselves (definition
            // searches) need the 3xx answer instead of automatic following.
            manual: builder(Policy::none(), total_timeout, false)?,
        })
    }

    /// [`Self::request`] with `GET`.
    pub fn get(&self, url: &str) -> Result<RequestBuilder, UrlError> {
        self.request(Method::GET, url)
    }

    /// [`Self::request`] with `POST`.
    pub fn post(&self, url: &str) -> Result<RequestBuilder, UrlError> {
        self.request(Method::POST, url)
    }

    /// Starts a request, or refuses the URL before anything is sent.
    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, UrlError> {
        self.request_with(&self.client, method, url)
    }

    /// Like [`Self::request`], for a response that streams longer than the 30 s
    /// total timeout. The caller must bound each read.
    pub fn streaming_request(&self, method: Method, url: &str) -> Result<RequestBuilder, UrlError> {
        self.request_with(&self.streaming, method, url)
    }

    /// Starts a release-file download. Redirects may cross hosts, unlike
    /// [`Self::request`], with [`check_url`] on every hop and no referer or
    /// cookie forwarding.
    pub fn download_request(&self, method: Method, url: &str) -> Result<RequestBuilder, UrlError> {
        self.request_with(&self.download, method, url)
    }

    /// Starts a request without following redirects, so the caller can check
    /// every hop against its own rules. No referer or cookies are kept.
    pub fn manual_request(&self, method: Method, url: &str) -> Result<RequestBuilder, UrlError> {
        self.request_with(&self.manual, method, url)
    }

    fn request_with(
        &self,
        client: &Client,
        method: Method,
        url: &str,
    ) -> Result<RequestBuilder, UrlError> {
        let url = Url::parse(url).map_err(|_| UrlError::Invalid)?;
        check_url(&url)?;
        Ok(client.request(method, url))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[tokio::test]
    async fn a_streaming_request_has_no_total_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut request = [0u8; 1024];
                    let _ = socket.read(&mut request).await;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                });
            }
        });
        let client = OutboundClient::build(None, Some(Duration::from_millis(50))).unwrap();
        let url = format!("http://{addr}/");
        assert!(client.get(&url).unwrap().send().await.is_err());
        let response = client
            .streaming_request(Method::GET, &url)
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"ok");
        assert!(matches!(
            client.streaming_request(Method::GET, "http://169.254.169.254/"),
            Err(UrlError::Address)
        ));
    }

    #[tokio::test]
    async fn request_pacer_spaces_clones_and_serializes_a_burst() {
        let pacer = RequestPacer::default();
        let shared = pacer.clone();
        pacer.wait(Duration::from_millis(120)).await;
        let started = Instant::now();
        let (first, second) = tokio::join!(
            shared.wait(Duration::from_millis(120)),
            pacer.wait(Duration::from_millis(120)),
        );
        let _: ((), ()) = (first, second);
        assert!(started.elapsed() >= Duration::from_millis(220));
    }

    #[test]
    fn retry_after_accepts_delta_seconds_and_http_dates() {
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let later = (now + chrono::Duration::seconds(90)).to_rfc2822();
        let earlier = (now - chrono::Duration::seconds(90)).to_rfc2822();

        assert_eq!(retry_after_value("45", now), Some(Duration::from_secs(45)));
        assert_eq!(
            retry_after_value(&later, now),
            Some(Duration::from_secs(90))
        );
        assert_eq!(retry_after_value(&earlier, now), Some(Duration::ZERO));
        assert_eq!(retry_after_value("not a date", now), None);
    }

    #[test]
    fn refuses_metadata_and_other_blocked_literals() {
        for blocked in [
            "http://169.254.169.254/",
            "http://[fe80::1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://0.0.0.0/",
            "http://255.255.255.255/",
            "http://224.0.0.1/",
            "http://[ff02::1]/",
            "http://[::]/",
        ] {
            assert_eq!(
                check_url(&url(blocked)),
                Err(UrlError::Address),
                "{blocked}"
            );
        }
    }

    /// One address of every blocked class, in literal and mapped form.
    const BLOCKED: [&str; 13] = [
        "169.254.169.254",
        "169.254.1.1",
        "fe80::1",
        "febf::1",
        "0.0.0.0",
        "::",
        "255.255.255.255",
        "224.0.0.1",
        "239.255.255.255",
        "ff02::1",
        "ff05::1",
        "::ffff:169.254.169.254",
        "::ffff:224.0.0.1",
    ];

    fn blocked_addr(text: &str) -> SocketAddr {
        let ip: IpAddr = text.parse().unwrap();
        SocketAddr::new(ip, 80)
    }

    #[tokio::test]
    async fn a_forwarded_url_refuses_every_blocked_class_as_a_literal() {
        for ip in BLOCKED {
            let text = if ip.contains(':') {
                format!("http://[{ip}]/file.nzb")
            } else {
                format!("http://{ip}/file.nzb")
            };
            assert_eq!(
                check_forwarded_url(&text).await,
                Err(UrlError::Address),
                "{text}"
            );
        }
        // The decimal form of 169.254.169.254 is the same literal address.
        assert_eq!(
            check_forwarded_url("http://2852039166/file.nzb").await,
            Err(UrlError::Address)
        );
    }

    #[tokio::test]
    async fn a_forwarded_url_needs_http_or_https_and_a_host() {
        for (text, error) in [
            ("ftp://example.org/file.nzb", UrlError::Scheme),
            ("file:///etc/passwd", UrlError::Scheme),
            ("magnet:?xt=urn:btih:abc", UrlError::Scheme),
            ("not a url", UrlError::Invalid),
        ] {
            assert_eq!(check_forwarded_url(text).await, Err(error), "{text}");
        }
    }

    #[tokio::test]
    async fn a_forwarded_url_allows_private_and_loopback_literals() {
        for text in [
            "http://192.168.1.10/file.nzb",
            "http://10.0.0.5/file.nzb",
            "http://127.0.0.1:9117/file.nzb",
            "http://[::1]/file.nzb",
            "http://[fd00::1]/file.nzb",
        ] {
            assert!(check_forwarded_url(text).await.is_ok(), "{text}");
        }
    }

    #[tokio::test]
    async fn a_forwarded_domain_name_is_resolved_and_checked() {
        // `localhost` resolves to loopback only, which is allowed.
        assert!(
            check_forwarded_url("http://localhost/file.nzb")
                .await
                .is_ok()
        );
        // A name that resolves to nothing passes: the fetching service
        // resolves it its own way (see check_forwarded_url).
        assert!(
            check_forwarded_url("http://indexer.invalid/file.nzb")
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_forwarded_name_that_resolves_to_a_blocked_address_is_refused() {
        // The resolver is passed in, so this needs no DNS: a name that
        // resolves to a blocked address is refused, for every class.
        for ip in BLOCKED {
            let blocked = blocked_addr(ip);
            let result =
                check_forwarded_url_with("http://evil.example/file.nzb", |_, _| async move {
                    Ok(vec![blocked])
                })
                .await;
            assert_eq!(result, Err(UrlError::Address), "{ip}");
        }
        let metadata = blocked_addr("169.254.169.254");
        let lan = blocked_addr("192.168.1.10");
        // One blocked address among allowed ones still refuses.
        let result = check_forwarded_url_with("http://evil.example/file.nzb", |_, _| async move {
            Ok(vec![lan, metadata])
        })
        .await;
        assert_eq!(result, Err(UrlError::Address));
        // A name that resolves only to allowed addresses passes.
        let result = check_forwarded_url_with("http://files.example/file.nzb", |_, _| async move {
            Ok(vec![lan])
        })
        .await;
        assert!(result.is_ok(), "{result:?}");
    }

    #[tokio::test]
    async fn a_forwarded_literal_is_refused_without_resolution() {
        // A literal address is decided by the literal check alone. The
        // resolver must not be consulted for it.
        let result = check_forwarded_url_with("http://169.254.169.254/file.nzb", |_, _| async {
            panic!("a literal address needs no resolution")
        })
        .await;
        assert_eq!(result, Err(UrlError::Address));
    }

    #[test]
    fn one_blocked_resolved_address_refuses_a_forwarded_url() {
        let lan = blocked_addr("192.168.1.10");
        for ip in BLOCKED {
            let blocked = blocked_addr(ip);
            assert_eq!(
                refuse_if_any_blocked(&[blocked]),
                Err(UrlError::Address),
                "{ip}"
            );
            // One blocked address among allowed ones still refuses: the
            // fetching service might pick it.
            assert_eq!(
                refuse_if_any_blocked(&[lan, blocked]),
                Err(UrlError::Address),
                "{ip}"
            );
        }
        assert_eq!(refuse_if_any_blocked(&[lan]), Ok(()));
        assert_eq!(refuse_if_any_blocked(&[]), Ok(()));
    }

    #[test]
    fn allows_local_network_and_names() {
        for allowed in [
            "http://192.168.1.10:8080/",
            "http://10.0.0.5/",
            "http://127.0.0.1:9117/",
            "http://localhost:9117/",
            "https://indexer.example/",
        ] {
            assert_eq!(check_url(&url(allowed)), Ok(()), "{allowed}");
        }
    }

    #[test]
    fn allows_http_and_https_only() {
        assert_eq!(check_url(&url("ftp://example.com/")), Err(UrlError::Scheme));
        assert_eq!(check_url(&url("file:///etc/passwd")), Err(UrlError::Scheme));
    }

    #[test]
    fn local_hosts_are_recognised() {
        for local in [
            "http://localhost/",
            "http://prowlarr:9696/",
            "http://192.168.1.10/",
            "http://10.0.0.5/",
            "http://172.16.0.1/",
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://nas.local/",
            "http://box.lan/",
            "http://nas.internal/",
            "http://printer.home.arpa/",
            "http://NAS.LOCAL/",
            "http://localhost./",
            "http://169.254.1.1/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.1.10]/",
            "http://[::ffff:127.0.0.1]/",
        ] {
            assert!(is_local(url(local).host().unwrap()), "{local}");
        }
        for public in [
            "http://indexer.example/",
            "http://8.8.8.8/",
            "http://[2001:db8::1]/",
            "http://[::ffff:8.8.8.8]/",
        ] {
            assert!(!is_local(url(public).host().unwrap()), "{public}");
        }
    }

    #[test]
    fn a_proxy_url_is_checked_and_shown_without_credentials() {
        let socks = Proxy::parse("socks5://user:secret@proxy.example:1080", true).unwrap();
        assert_eq!(socks.display(), "socks5h://proxy.example:1080");
        // `socks5h` is accepted as written, and shown without credentials.
        let socks_h = Proxy::parse("socks5h://user:secret@proxy.example:1080", true).unwrap();
        assert_eq!(socks_h.display(), "socks5h://proxy.example:1080");
        assert_eq!(
            Proxy::parse("https://user:secret@proxy.example:8443", true)
                .unwrap()
                .display(),
            "https://proxy.example:8443"
        );
        assert!(socks.has_credentials());
        assert!(!format!("{socks:?}").contains("secret"));
        let socks4 = Proxy::parse("socks4://user:secret@proxy.example:1080", true).unwrap();
        assert_eq!(socks4.display(), "socks4://proxy.example:1080");
        assert!(socks4.has_credentials());
        assert!(!format!("{socks4:?}").contains("secret"));
        assert!(
            !Proxy::parse("http://proxy:3128", true)
                .unwrap()
                .has_credentials()
        );

        assert_eq!(
            Proxy::parse("ftp://proxy", true).unwrap_err(),
            ProxyError::Scheme
        );
        assert_eq!(
            Proxy::parse("proxy", true).unwrap_err(),
            ProxyError::Invalid
        );
        assert_eq!(
            Proxy::parse("http://169.254.169.254:3128", true).unwrap_err(),
            ProxyError::Address
        );
    }

    /// A proxy that records the first line of each request and answers 200.
    async fn recording_proxy() -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buffer = [0; 2048];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&buffer[..read]);
                    log.lock()
                        .unwrap()
                        .push(text.lines().next().unwrap_or_default().to_owned());
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nproxied")
                        .await;
                });
            }
        });
        (addr, seen)
    }

    #[tokio::test]
    async fn a_proxied_request_goes_to_the_proxy() {
        let (proxy, seen) = recording_proxy().await;
        let proxy = Proxy::parse(&format!("http://{proxy}"), true).unwrap();
        let client = OutboundClient::with_proxy(&proxy).unwrap();
        // The name does not resolve: only the proxy can answer.
        let body = client
            .request(Method::GET, "http://indexer.example/api?t=caps")
            .unwrap()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "proxied");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["GET http://indexer.example/api?t=caps HTTP/1.1"]
        );
    }

    #[tokio::test]
    async fn a_proxied_request_still_refuses_a_blocked_literal() {
        let (proxy_addr, seen) = recording_proxy().await;
        let proxy = Proxy::parse(&format!("http://{proxy_addr}"), true).unwrap();
        let client = OutboundClient::with_proxy(&proxy).unwrap();
        // The proxy resolves names, but the check on the URL text still runs:
        // a blocked literal is refused before the proxy sees anything.
        assert!(
            client
                .request(Method::GET, "http://169.254.169.254/")
                .is_err()
        );
        assert!(
            client
                .request(Method::GET, "ftp://indexer.example/")
                .is_err()
        );
        assert!(seen.lock().unwrap().is_empty());
    }

    /// A SOCKS5 proxy that records the CONNECT target and the request line
    /// sent through the tunnel, then answers 200.
    async fn recording_socks5_proxy() -> (
        SocketAddr,
        Arc<std::sync::Mutex<Vec<String>>>,
        Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let target = Arc::new(std::sync::Mutex::new(None));
        let (lines_log, target_log) = (lines.clone(), target.clone());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (lines, target) = (lines_log.clone(), target_log.clone());
                tokio::spawn(async move {
                    // Greeting: version, method count, methods. No auth.
                    let mut greeting = [0u8; 2];
                    socket.read_exact(&mut greeting).await.unwrap();
                    let mut methods = vec![0u8; usize::from(greeting[1])];
                    socket.read_exact(&mut methods).await.unwrap();
                    socket.write_all(&[0x05, 0x00]).await.unwrap();
                    // CONNECT request: version, command, reserved, address type.
                    let mut header = [0u8; 4];
                    socket.read_exact(&mut header).await.unwrap();
                    let host = match header[3] {
                        0x03 => {
                            let mut len = [0u8; 1];
                            socket.read_exact(&mut len).await.unwrap();
                            let mut name = vec![0u8; usize::from(len[0])];
                            socket.read_exact(&mut name).await.unwrap();
                            String::from_utf8_lossy(&name).into_owned()
                        }
                        0x01 => {
                            let mut ip = [0u8; 4];
                            socket.read_exact(&mut ip).await.unwrap();
                            std::net::Ipv4Addr::from(ip).to_string()
                        }
                        _ => {
                            let mut ip = [0u8; 16];
                            socket.read_exact(&mut ip).await.unwrap();
                            std::net::Ipv6Addr::from(ip).to_string()
                        }
                    };
                    let mut port = [0u8; 2];
                    socket.read_exact(&mut port).await.unwrap();
                    let port = u16::from_be_bytes(port);
                    *target.lock().unwrap() = Some(format!("{host}:{port}"));
                    // Success, bound address 127.0.0.1:0.
                    socket
                        .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                        .await
                        .unwrap();
                    let mut buffer = [0; 4096];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&buffer[..read]);
                    lines
                        .lock()
                        .unwrap()
                        .push(text.lines().next().unwrap_or_default().to_owned());
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nproxied")
                        .await;
                });
            }
        });
        (addr, lines, target)
    }

    #[tokio::test]
    async fn a_socks5_request_lets_the_proxy_resolve_the_name() {
        let (proxy_addr, lines, target) = recording_socks5_proxy().await;
        // `socks5://` is stored as written and sent as `socks5h://`, so the
        // name goes to the proxy instead of being resolved here. The name
        // does not resolve locally: only the proxy can answer.
        let proxy = Proxy::parse(&format!("socks5://{proxy_addr}"), true).unwrap();
        let client = OutboundClient::with_proxy(&proxy).unwrap();
        let body = client
            .request(Method::GET, "http://indexer.example:8080/api?t=caps")
            .unwrap()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "proxied");
        // A domain CONNECT target (not an IP) proves remote resolution.
        assert_eq!(
            target.lock().unwrap().as_deref(),
            Some("indexer.example:8080")
        );
        assert_eq!(
            lines.lock().unwrap().as_slice(),
            ["GET /api?t=caps HTTP/1.1"]
        );
    }

    /// A SOCKS4 proxy that records the requested address and the request
    /// line sent through the tunnel, then answers 200.
    async fn recording_socks4_proxy() -> (
        SocketAddr,
        Arc<std::sync::Mutex<Vec<String>>>,
        Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let target = Arc::new(std::sync::Mutex::new(None));
        let (lines_log, target_log) = (lines.clone(), target.clone());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (lines, target) = (lines_log.clone(), target_log.clone());
                tokio::spawn(async move {
                    let mut header = [0u8; 8];
                    socket.read_exact(&mut header).await.unwrap();
                    let port = u16::from_be_bytes([header[2], header[3]]);
                    let ip = std::net::Ipv4Addr::new(header[4], header[5], header[6], header[7]);
                    let mut user = Vec::new();
                    loop {
                        let mut byte = [0u8; 1];
                        socket.read_exact(&mut byte).await.unwrap();
                        if byte[0] == 0 {
                            break;
                        }
                        user.push(byte[0]);
                    }
                    *target.lock().unwrap() = Some(format!(
                        "{ip}:{port} user={}",
                        String::from_utf8_lossy(&user)
                    ));
                    // Granted, empty port and address.
                    socket
                        .write_all(&[0x00, 0x5a, 0x00, 0x00, 0, 0, 0, 0])
                        .await
                        .unwrap();
                    let mut buffer = [0; 4096];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&buffer[..read]);
                    lines
                        .lock()
                        .unwrap()
                        .push(text.lines().next().unwrap_or_default().to_owned());
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nproxied")
                        .await;
                });
            }
        });
        (addr, lines, target)
    }

    #[tokio::test]
    async fn a_socks4_request_goes_through_the_proxy() {
        let (proxy_addr, lines, target) = recording_socks4_proxy().await;
        let proxy = Proxy::parse(&format!("socks4://{proxy_addr}"), false).unwrap();
        let client = OutboundClient::with_proxy(&proxy).unwrap();
        let body = client
            .request(Method::GET, "http://127.0.0.1:8080/api?t=caps")
            .unwrap()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "proxied");
        assert_eq!(
            target.lock().unwrap().as_deref(),
            Some("127.0.0.1:8080 user=")
        );
        assert_eq!(
            lines.lock().unwrap().as_slice(),
            ["GET /api?t=caps HTTP/1.1"]
        );
    }

    #[tokio::test]
    async fn system_proxy_environment_variables_are_ignored() {
        // The child run (spawned below with the variables set) does the
        // requests. Environment variables are process-wide and setting them
        // needs `unsafe`, which this crate forbids, so they are set on the
        // child process instead of racing the other tests in this one.
        const CHILD: &str = "UNSEENARR_TEST_SYSTEM_PROXY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // Both variables point at a dead proxy: honouring them would
            // fail every request below.
            let ok = serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".into()).await;
            let client = OutboundClient::new().unwrap();
            let response = client
                .request(Method::GET, &format!("http://127.0.0.1:{}/", ok.port()))
                .unwrap()
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);

            let (proxy_addr, _) = recording_proxy().await;
            let proxy = Proxy::parse(&format!("http://{proxy_addr}"), true).unwrap();
            let client = OutboundClient::with_proxy(&proxy).unwrap();
            let body = client
                .request(Method::GET, "http://indexer.example/api?t=caps")
                .unwrap()
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert_eq!(body, "proxied");
            return;
        }

        let dead = "http://127.0.0.1:1";
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "system_proxy_environment_variables_are_ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .envs([
                ("HTTP_PROXY", dead),
                ("http_proxy", dead),
                ("HTTPS_PROXY", dead),
                ("https_proxy", dead),
                ("ALL_PROXY", dead),
                ("all_proxy", dead),
            ])
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .status()
            .unwrap();
        assert!(status.success(), "child test failed: {status}");
    }

    #[tokio::test]
    async fn a_local_address_bypasses_the_proxy_only_when_asked() {
        let (proxy_addr, seen) = recording_proxy().await;
        let (target, _) = recording_proxy().await;
        let local = format!("http://127.0.0.1:{}/", target.port());

        let bypass = Proxy::parse(&format!("http://{proxy_addr}"), true).unwrap();
        let client = OutboundClient::with_proxy(&bypass).unwrap();
        client
            .request(Method::GET, &local)
            .unwrap()
            .send()
            .await
            .unwrap();
        assert!(seen.lock().unwrap().is_empty(), "went through the proxy");

        let through = Proxy::parse(&format!("http://{proxy_addr}"), false).unwrap();
        let client = OutboundClient::with_proxy(&through).unwrap();
        client
            .request(Method::GET, &local)
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn request_is_refused_before_it_is_sent() {
        let client = OutboundClient::new().unwrap();
        assert!(
            client
                .request(Method::GET, "http://169.254.169.254/")
                .is_err()
        );
        assert!(client.request(Method::GET, "nonsense").is_err());
    }

    #[tokio::test]
    async fn post_refuses_a_blocked_literal() {
        let client = OutboundClient::new().unwrap();
        assert!(client.post("http://169.254.169.254/hook").is_err());
    }

    #[tokio::test]
    async fn resolver_drops_blocked_addresses() {
        // `localhost` resolves to loopback only, which is allowed.
        let name: Name = "localhost".parse().unwrap();
        let addrs: Vec<_> = GuardedResolver.resolve(name).await.unwrap().collect();
        assert!(!addrs.is_empty() && addrs.iter().all(|a| !is_blocked(a.ip())));
    }

    #[test]
    fn a_name_that_resolves_to_a_blocked_address_is_refused() {
        let lan: SocketAddr = "192.168.1.10:0".parse().unwrap();
        for ip in BLOCKED {
            let blocked = blocked_addr(ip);
            assert_eq!(
                allowed_addresses([blocked].into_iter()),
                Err(UrlError::Address),
                "{ip}"
            );
            // Our own requests drop the blocked address and keep the rest.
            assert_eq!(
                allowed_addresses([blocked, lan].into_iter()),
                Ok(vec![lan]),
                "{ip}"
            );
        }
    }

    /// Answers every connection with `response` and returns its address.
    async fn serve(response: String) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let response = response.clone();
                tokio::spawn(async move {
                    let mut buffer = [0; 1024];
                    let _ = socket.read(&mut buffer).await;
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn reaches_localhost_and_does_not_follow_a_redirect_to_another_host() {
        let client = OutboundClient::new().unwrap();

        let ok = serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".into()).await;
        let response = client
            .request(Method::GET, &format!("http://localhost:{}/", ok.port()))
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);

        // The redirect points at the metadata address: it is not followed.
        let redirect = serve(
            "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\n\r\n"
                .into(),
        )
        .await;
        let response = client
            .request(
                Method::GET,
                &format!("http://localhost:{}/", redirect.port()),
            )
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
    }

    #[tokio::test]
    async fn follows_a_redirect_on_the_same_host_and_stops_after_five() {
        let client = OutboundClient::new().unwrap();

        // The server redirects to itself forever.
        let looping = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = looping.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = looping.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buffer = [0; 1024];
                    let _ = socket.read(&mut buffer).await;
                    let reply = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/\r\nContent-Length: 0\r\n\r\n"
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        let result = client
            .request(Method::GET, &format!("http://127.0.0.1:{port}/"))
            .unwrap()
            .send()
            .await;
        assert!(result.unwrap_err().is_redirect());
    }

    #[test]
    fn a_redirect_must_keep_the_origin_or_upgrade_to_https() {
        for (from, to, allowed) in [
            (
                "https://indexer.example/api",
                "https://indexer.example/v1",
                true,
            ),
            (
                "https://indexer.example:443/api",
                "https://indexer.example/v1",
                true,
            ),
            (
                "https://indexer.example/api",
                "http://indexer.example/api",
                false,
            ),
            (
                "http://indexer.example/api",
                "https://indexer.example/api",
                true,
            ),
            (
                "http://indexer.example:8080/api",
                "https://indexer.example/api",
                false,
            ),
            (
                "https://indexer.example/api",
                "https://indexer.example:8443/api",
                false,
            ),
            (
                "https://indexer.example/api",
                "https://other.example/api",
                false,
            ),
        ] {
            assert_eq!(
                keeps_credentials_safe(&url(from), &url(to)),
                allowed,
                "{from} -> {to}"
            );
        }
    }

    /// A chain of `hops` redirects on one origin, ending with a 200 answer.
    async fn redirect_chain(hops: usize) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buffer = [0; 1024];
                    let _ = socket.read(&mut buffer).await;
                    let count = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let reply = if count < hops {
                        "HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\n\r\n"
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"
                    };
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn follows_exactly_five_redirects_and_refuses_a_sixth() {
        let client = OutboundClient::new().unwrap();
        let five = redirect_chain(5).await;
        let response = client
            .request(Method::GET, &format!("http://127.0.0.1:{}/", five.port()))
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);

        let six = redirect_chain(6).await;
        let error = client
            .request(Method::GET, &format!("http://127.0.0.1:{}/", six.port()))
            .unwrap()
            .send()
            .await
            .unwrap_err();
        assert!(error.is_redirect());
    }

    #[tokio::test]
    async fn a_download_redirect_may_cross_hosts_without_forwarding_credentials() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let target = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/file.torrent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(b"torrent".to_vec(), "application/x-bittorrent"),
            )
            .expect(1)
            .mount(&target)
            .await;
        let redirect = MockServer::start().await;
        let location = format!("{}/file.torrent", target.uri());
        Mock::given(method("GET"))
            .and(path("/download"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", location.as_str()))
            .mount(&redirect)
            .await;

        let client = OutboundClient::new().unwrap();
        let response = client
            .download_request(
                Method::GET,
                &format!(
                    "{}/download?apikey=secret&passkey=tracker-secret",
                    redirect.uri()
                ),
            )
            .unwrap()
            .header("authorization", "Bearer secret")
            .header("cookie", "session=secret")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"torrent");

        let requests = target.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.url.path(), "/file.torrent");
        assert_eq!(request.url.query(), None);
        for name in ["authorization", "cookie", "referer"] {
            assert!(
                request.headers.get(name).is_none(),
                "{name} reached the redirect target"
            );
        }
        // The same request without the download policy does not leave the host.
        let blocked = client
            .request(
                Method::GET,
                &format!("{}/download?apikey=secret", redirect.uri()),
            )
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(blocked.status(), 302);
    }

    #[tokio::test]
    async fn a_download_redirect_to_a_magnet_stays_a_redirect_response() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let magnet = "magnet:?xt=urn:btih:aaaabbbbccccddddeeeeffff0000111122223333";
        Mock::given(method("GET"))
            .and(path("/download"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", magnet))
            .mount(&server)
            .await;
        let client = OutboundClient::new().unwrap();
        let response = client
            .download_request(Method::GET, &format!("{}/download", server.uri()))
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(
            response
                .headers()
                .get("location")
                .unwrap()
                .to_str()
                .unwrap(),
            magnet
        );
    }

    #[tokio::test]
    async fn a_redirect_to_another_port_is_not_followed() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let target_hits = hits.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = target.accept().await.unwrap();
                target_hits.fetch_add(1, Ordering::SeqCst);
                let mut buffer = [0u8; 1024];
                let _ = socket.read(&mut buffer).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
            }
        });
        let redirect = serve(format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/target\r\nContent-Length: 0\r\n\r\n",
            target_addr.port()
        ))
        .await;
        let client = OutboundClient::new().unwrap();
        let response = client
            .request(
                Method::GET,
                &format!("http://127.0.0.1:{}/", redirect.port()),
            )
            .unwrap()
            .header("X-Api-Key", "secret")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
}
