// Server option validation. Pure: no host imports.

pub(crate) const DEFAULT_API_URL: &str = "https://api.cloudinary.com/v1_1";
pub(crate) const DEFAULT_MAX_PAGES: u32 = 20;
pub(crate) const DEFAULT_MAX_UPDATES: u32 = 500;

// cloud names are lowercase letters, digits, '_' and '-'
pub(crate) fn validate_cloud_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "invalid cloud_name '{name}': expected lowercase letters, digits, '_' or '-'"
        ))
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum SecretSource {
    Vault(String),
    Plain(String),
}

// exactly one of `api_secret_id` (Vault) and `api_secret` must be set
pub(crate) fn secret_source(
    api_secret: Option<String>,
    api_secret_id: Option<String>,
) -> Result<SecretSource, String> {
    match (api_secret, api_secret_id) {
        (Some(_), Some(_)) => {
            Err("set only one of the server options 'api_secret_id' and 'api_secret'".to_owned())
        }
        (None, Some(id)) => Ok(SecretSource::Vault(id)),
        (Some(secret), None) => Ok(SecretSource::Plain(secret)),
        (None, None) => Err(
            "missing server option 'api_secret_id' (Vault secret id) or 'api_secret'".to_owned(),
        ),
    }
}

// `api_url` receives the API key and secret, so it must be a plain https base
// URL: no embedded credentials, query or fragment. `http://` is allowed only
// with `allow_insecure_api_url 'true'` (local mocks). Errors never echo the
// URL beyond its scheme and host.
pub(crate) fn validate_api_url(url: &str, allow_insecure: Option<&str>) -> Result<(), String> {
    const OPT: &str = "server option 'api_url'";
    let invalid_host = || format!("{OPT} has an invalid host");
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("{OPT} must be an https:// URL"))?;
    if scheme.eq_ignore_ascii_case("http") {
        if allow_insecure != Some("true") {
            return Err(format!(
                "{OPT} must use https://; http:// sends credentials unencrypted and is \
                 accepted only with allow_insecure_api_url 'true'"
            ));
        }
    } else if !scheme.eq_ignore_ascii_case("https") {
        return Err(format!("{OPT} must be an https:// URL"));
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(format!(
            "{OPT} must not contain whitespace, control characters or '\\'"
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(format!("{OPT} must not contain credentials (user@host)"));
    }
    let (host, port) = match authority.strip_prefix('[') {
        // IPv6 literal: [addr] or [addr]:port
        Some(v6) => {
            let (addr, after) = v6.split_once(']').ok_or_else(invalid_host)?;
            let addr_ok = !addr.is_empty()
                && addr
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
            if !addr_ok {
                return Err(invalid_host());
            }
            match after {
                "" => (addr, None),
                p => (addr, Some(p.strip_prefix(':').ok_or_else(invalid_host)?)),
            }
        }
        None => {
            let (host, port) = match authority.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            };
            if host.is_empty() {
                return Err(format!("{OPT} must include a host"));
            }
            let host_ok = host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_');
            if !host_ok {
                return Err(invalid_host());
            }
            (host, port)
        }
    };
    if let Some(p) = port
        && (p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!("{OPT} has an invalid port (host '{host}')"));
    }
    if rest.contains(['?', '#']) {
        return Err(format!(
            "{OPT} must not contain a query string or fragment (host '{host}')"
        ));
    }
    Ok(())
}

// a positive integer option, or its default when unset
pub(crate) fn positive_option(
    name: &str,
    value: Option<String>,
    default: u32,
) -> Result<u32, String> {
    match value {
        None => Ok(default),
        Some(v) => v
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("server option '{name}' must be a positive integer, got '{v}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_names() {
        assert!(validate_cloud_name("demo").is_ok());
        assert!(validate_cloud_name("my-cloud_2").is_ok());
        assert!(validate_cloud_name("").is_err());
        assert!(validate_cloud_name("Demo").is_err());
        assert!(validate_cloud_name("demo/../x").is_err());
        assert!(validate_cloud_name("a b").is_err());
    }

    #[test]
    fn secret_options() {
        assert_eq!(
            secret_source(None, Some("id".into())),
            Ok(SecretSource::Vault("id".into()))
        );
        assert_eq!(
            secret_source(Some("s".into()), None),
            Ok(SecretSource::Plain("s".into()))
        );
        assert!(
            secret_source(Some("s".into()), Some("id".into()))
                .unwrap_err()
                .contains("only one")
        );
        assert!(secret_source(None, None).unwrap_err().contains("missing"));
    }

    #[test]
    fn api_urls_accepted() {
        assert!(validate_api_url(DEFAULT_API_URL, None).is_ok());
        assert!(validate_api_url("https://api.cloudinary.com/v1_1/", None).is_ok());
        assert!(validate_api_url("https://proxy.example.com:8443/v1_1", None).is_ok());
        assert!(validate_api_url("https://[::1]:8443/v1_1", None).is_ok());
        assert!(validate_api_url("https://host", Some("false")).is_ok());
        assert!(validate_api_url("http://cldfdw-mock:8080/v1_1", Some("true")).is_ok());
    }

    #[test]
    fn api_urls_rejected() {
        let err = |url: &str, allow: Option<&str>| validate_api_url(url, allow).unwrap_err();
        // http only with allow_insecure_api_url exactly 'true'
        for allow in [
            None,
            Some("false"),
            Some("TRUE"),
            Some("yes"),
            Some(" true"),
        ] {
            let e = err("http://cldfdw-mock:8080/v1_1", allow);
            assert!(
                e.contains("'api_url'") && e.contains("allow_insecure_api_url"),
                "{e}"
            );
        }
        // other schemes are always errors
        for url in [
            "ftp://host/x",
            "file:///etc/passwd",
            "api.cloudinary.com/v1_1",
            "",
        ] {
            assert!(err(url, Some("true")).contains("'api_url'"), "{url}");
        }
        assert!(err("https://", None).contains("host"));
        assert!(err("https:///v1_1", None).contains("host"));
        assert!(err("https://:443/v1_1", None).contains("host"));
        assert!(err("https://user:pw@evil.example/v1_1", None).contains("credentials"));
        assert!(err("https://evil.example@api.cloudinary.com", None).contains("credentials"));
        assert!(err("https://host/v1_1?x=1", None).contains("query"));
        assert!(err("https://host/v1_1#frag", None).contains("fragment"));
        assert!(err("https://host?x", None).contains("query"));
        assert!(err("https://host:80x/v1_1", None).contains("port"));
        assert!(err("https://host:/v1_1", None).contains("port"));
        assert!(err("https://ev il/v1_1", None).contains("whitespace"));
        assert!(err("https://evil.example\\@api.cloudinary.com", None).contains("'\\'"));
        assert!(err("https://ho%73t/v1_1", None).contains("invalid host"));
        assert!(err("https://[zz]/v1_1", None).contains("invalid host"));
    }

    #[test]
    fn api_url_errors_do_not_echo_path_query_or_credentials() {
        for url in [
            "https://user:hunter2@evil.example/secretpath",
            "https://host/secretpath?token=hunter2",
            "https://host/secretpath#hunter2",
            "http://host/secretpath?token=hunter2",
            "gopher://hunter2/secretpath",
            "https://host:hunter2/secretpath",
        ] {
            let e = validate_api_url(url, None).unwrap_err();
            assert!(e.contains("'api_url'"), "{e}");
            assert!(!e.contains("hunter2") && !e.contains("secretpath"), "{e}");
        }
    }

    #[test]
    fn positive_options() {
        assert_eq!(positive_option("max_pages", None, 20), Ok(20));
        assert_eq!(positive_option("max_pages", Some(" 5 ".into()), 20), Ok(5));
        assert!(positive_option("max_pages", Some("0".into()), 20).is_err());
        assert!(
            positive_option("max_pages", Some("-1".into()), 20)
                .unwrap_err()
                .contains("'max_pages'")
        );
    }
}
