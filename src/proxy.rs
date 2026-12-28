//! Which proxy a request goes through: the usual environment variables, else the
//! one set in Windows. Each scheme has its own, so a machine that only proxies
//! https still reaches the plain-http connectivity check directly.

use ureq::Proxy;
use ureq::http::Uri;

struct Settings {
    server: String,
    bypass: bool,
}

/// The proxy for a request to `url`, if it needs one.
pub fn for_request(url: &str) -> Option<Proxy> {
    let uri: Uri = url.parse().ok()?;
    let (scheme, host) = (uri.scheme_str()?, uri.host()?.to_lowercase());
    let set = from_environment(scheme, &host).unwrap_or_else(|| from_system(scheme, &host))?;
    if set.bypass { None } else { Proxy::new(&set.server).ok() }
}

/// `None` when the environment says nothing about proxies at all.
fn from_environment(scheme: &str, host: &str) -> Option<Option<Settings>> {
    // Lower case wins. An empty value counts as unset.
    let var = |name: &str| {
        let lower = format!("{name}_proxy");
        let value = std::env::var(&lower).or_else(|_| std::env::var(lower.to_uppercase()));
        value.ok().filter(|v| !v.is_empty())
    };
    let (http, https) = (var("http"), var("https"));
    if http.is_none() && https.is_none() {
        return None;
    }
    let server = if scheme == "https" { https } else { http };
    let bypass = var("no").is_some_and(|list| in_no_proxy(&list, host));
    Some(server.map(|server| Settings { server, bypass }))
}

/// `no_proxy` lists domains, each covering its subdomains, or is `*` for all.
fn in_no_proxy(list: &str, host: &str) -> bool {
    list == "*"
        || list.split(',').any(|name| {
            let name = name.trim().trim_start_matches('.').to_lowercase();
            !name.is_empty()
                && host.strip_suffix(&name).is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
        })
}

#[cfg(not(windows))]
fn from_system(_scheme: &str, _host: &str) -> Option<Settings> {
    None
}

#[cfg(windows)]
fn from_system(scheme: &str, host: &str) -> Option<Settings> {
    let key = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    if key.get_u32("ProxyEnable").unwrap_or(0) == 0 {
        return None;
    }
    let server = windows_server(&key.get_string("ProxyServer").ok()?, scheme)?;
    let exceptions = key.get_string("ProxyOverride").unwrap_or_default();
    Some(Settings { server, bypass: in_windows_exceptions(&exceptions, host) })
}

/// `host:port` for everything, or a list such as `http=a:1;https=b:2`.
#[cfg(any(windows, test))]
fn windows_server(value: &str, scheme: &str) -> Option<String> {
    let server = if value.contains(['=', ';']) {
        value.split(';').find_map(|p| p.split_once('=').filter(|(k, _)| *k == scheme))?.1
    } else {
        value
    };
    let server = server.trim();
    match server {
        "" => None,
        s if s.contains("://") => Some(s.to_owned()),
        s => Some(format!("http://{s}")),
    }
}

/// Windows' own list: names with `*` wildcards, and `<local>` for undotted ones.
#[cfg(any(windows, test))]
fn in_windows_exceptions(list: &str, host: &str) -> bool {
    list.split(';').map(str::trim).any(|test| match test {
        "" => false,
        "<local>" => !host.contains('.'),
        test => wildcard(test.to_lowercase().as_bytes(), host.as_bytes()),
    })
}

#[cfg(any(windows, test))]
fn wildcard(pattern: &[u8], s: &[u8]) -> bool {
    match pattern.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|i| wildcard(rest, &s[i..])),
        Some((c, rest)) => s.split_first().is_some_and(|(d, s)| c == d && wildcard(rest, s)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_proxy_covers_subdomains_only() {
        let list = "localhost, .example.com,Test.org";
        for host in ["localhost", "example.com", "a.example.com", "test.org"] {
            assert!(in_no_proxy(list, host), "{host}");
        }
        for host in ["notexample.com", "example.com.au", "org"] {
            assert!(!in_no_proxy(list, host), "{host}");
        }
        assert!(in_no_proxy("*", "anything"));
        assert!(!in_no_proxy("", "anything"));
    }

    #[test]
    fn windows_settings() {
        assert_eq!(windows_server("p:8080", "https").as_deref(), Some("http://p:8080"));
        assert_eq!(windows_server("http=a:1;https=b:2", "https").as_deref(), Some("http://b:2"));
        assert_eq!(windows_server("http=a:1", "https"), None);
        assert!(in_windows_exceptions("10.*; *.corp;<local>", "wiki.corp"));
        assert!(in_windows_exceptions("<local>", "intranet"));
        assert!(!in_windows_exceptions("10.*;<local>", "phys.org"));
    }
}
