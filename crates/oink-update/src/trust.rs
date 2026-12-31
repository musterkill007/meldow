//! Reviewed release roots are compiled into binaries. No environment/IPC override.
use crate::{Error, MAC_EPOCH, PRODUCT, WINDOWS_EPOCH};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
#[derive(Clone, Debug)]
pub struct Roots {
    pub key: [u8; 32],
    pub signer_spki_sha256: Vec<String>,
}
#[derive(Deserialize)]
struct Config {
    schema: u32,
    product: String,
    repository: Option<String>,
    feed_origin: Option<String>,
    windows: Vec<Windows>,
    mac: Mac,
}
#[derive(Deserialize)]
struct Windows {
    enabled: bool,
    epoch: String,
    public_key: Option<String>,
    authenticode_spki_sha256: Vec<String>,
}
#[derive(Deserialize)]
struct Mac {
    enabled: bool,
    epoch: String,
    public_key: Option<String>,
}
const CONFIG: &[u8] = include_bytes!("../../../packaging/update-trust.json");

impl Config {
    fn read(raw: &[u8]) -> Result<Self, Error> {
        let config: Config = crate::feed::strict_json(raw)?;
        if config.schema != 1 || config.product != PRODUCT {
            return Err(Error::NotConfigured);
        }
        Ok(config)
    }

    // A manual-only build has neither a repository nor a feed. No network
    // request may be built from a relative URL or an inherited release host.
    fn origin(&self) -> Result<&str, Error> {
        let repo = self.repository.as_deref().ok_or(Error::NotConfigured)?;
        let (owner, name) = repo.split_once('/').ok_or(Error::NotConfigured)?;
        if owner.eq_ignore_ascii_case("oinkvm")
            || [owner, name].iter().any(|part| {
                part.is_empty()
                    || matches!(*part, "." | "..")
                    || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
        {
            return Err(Error::NotConfigured);
        }
        let raw = self.feed_origin.as_deref().ok_or(Error::NotConfigured)?;
        let url = url::Url::parse(raw).map_err(|_| Error::NotConfigured)?;
        let host = url.domain().ok_or(Error::NotConfigured)?;
        // Raw GitHub content is shared across repositories. Allow only the
        // Test feed branch of the repository compiled into this product.
        if host == "raw.githubusercontent.com" {
            if self.product != "app.meldow.test" || raw != format!("https://{host}/{repo}/meldow-test-feed") {
                return Err(Error::NotConfigured);
            }
            return Ok(raw);
        }
        // The feed has a host of its own, or it is the project site that
        // GitHub Pages serves one directory below the account's host.
        let path = match url.path() {
            "/" => "",
            path => path,
        };
        let directory = path.strip_prefix('/').unwrap_or_default();
        if raw != format!("https://{host}{path}")
            || matches!(directory, "." | "..")
            || !directory
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || !host.contains('.')
            || host.ends_with('.')
            || host.ends_with(".hachiwii.com")
            || host == "hachiwii.com"
        {
            return Err(Error::NotConfigured);
        }
        Ok(raw)
    }
}

#[cfg(not(feature = "test-feed"))]
pub(crate) fn windows_origin() -> Result<String, Error> {
    let (_, origin) = windows_release(CONFIG)?;
    Ok(origin)
}

/// Release qualification is independent of whether Sparkle was linked or a key installed.
pub fn mac_enabled() -> bool {
    mac_configured(CONFIG).is_ok()
}
fn mac_configured(raw: &[u8]) -> Result<(), Error> {
    let config = Config::read(raw)?;
    config.origin()?;
    if !config.mac.enabled || config.mac.epoch != MAC_EPOCH {
        return Err(Error::NotConfigured);
    }
    let key = STANDARD
        .decode(config.mac.public_key.ok_or(Error::NotConfigured)?)
        .map_err(|_| Error::NotConfigured)?;
    if key.len() != 32 {
        return Err(Error::NotConfigured);
    }
    Ok(())
}
pub fn compiled() -> Result<Roots, Error> {
    #[cfg(feature = "test-feed")]
    {
        Config::read(CONFIG)?;
        // RFC 8032 public TEST key. No production secret or config override.
        let public = STANDARD
            .decode("11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=")
            .map_err(|_| Error::NotConfigured)?;
        Ok(Roots {
            key: public.try_into().map_err(|_| Error::NotConfigured)?,
            signer_spki_sha256: vec![],
        })
    }
    #[cfg(not(feature = "test-feed"))]
    windows_configured(CONFIG)
}
#[cfg_attr(all(feature = "test-feed", not(test)), allow(dead_code))]
fn windows_configured(raw: &[u8]) -> Result<Roots, Error> {
    windows_release(raw).map(|(roots, _)| roots)
}
fn windows_release(raw: &[u8]) -> Result<(Roots, String), Error> {
    let config = Config::read(raw)?;
    let origin = config.origin()?.to_owned();
    let windows = windows_entry(config)?;
    if !windows.enabled {
        return Err(Error::NotConfigured);
    }
    let key = STANDARD
        .decode(windows.public_key.ok_or(Error::NotConfigured)?)
        .map_err(|_| Error::NotConfigured)?;
    validate_pins(&windows.authenticode_spki_sha256)?;
    Ok((
        Roots {
            key: key.try_into().map_err(|_| Error::NotConfigured)?,
            signer_spki_sha256: windows.authenticode_spki_sha256,
        },
        origin,
    ))
}
fn windows_entry(config: Config) -> Result<Windows, Error> {
    config
        .windows
        .into_iter()
        .find(|e| e.epoch == WINDOWS_EPOCH)
        .ok_or(Error::NotConfigured)
}
fn validate_pins(pins: &[String]) -> Result<(), Error> {
    if pins
        .iter()
        .any(|pin| pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    {
        return Err(Error::NotConfigured);
    }
    Ok(())
}
impl Roots {
    pub fn feed(&self) -> crate::feed::Trust<'_> {
        crate::feed::Trust {
            epoch: WINDOWS_EPOCH,
            key: &self.key,
        }
    }
}

#[derive(Debug)]
pub struct LocalRoots {
    pub signer_spki_sha256: Vec<String>,
}
/// Local MSI authority is the elevated installed CLI's kernel token. Compiled
/// package pins still apply, even when the independent feed gate/key is absent.
/// This type has no manifest key and cannot be used to verify a feed.
pub fn local_packages() -> Result<LocalRoots, Error> {
    local_configured(CONFIG)
}
fn local_configured(raw: &[u8]) -> Result<LocalRoots, Error> {
    let windows = windows_entry(Config::read(raw)?)?;
    validate_pins(&windows.authenticode_spki_sha256)?;
    Ok(LocalRoots {
        signer_spki_sha256: windows.authenticode_spki_sha256,
    })
}

/// A TEST-only candidate can withhold health proof to qualify real rollback.
/// This is compiled into that candidate; neither IPC nor runtime env enables it.
pub fn health_ready(ready: bool) -> bool {
    #[cfg(feature = "test-feed")]
    if env!("OINK_WINDOWS_UPDATE_TEST_FAIL_HEALTH") == "1" {
        return false;
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::*;
    fn configured_fixture() -> serde_json::Value {
        let mut config: serde_json::Value = serde_json::from_slice(CONFIG).unwrap();
        config["repository"] = "example/meldow".into();
        config["feed_origin"] = "https://updates.example.test".into();
        config
    }
    #[test]
    fn neither_key_alone_can_activate_an_unowned_origin() {
        let mut config = configured_fixture();
        config["mac"]["enabled"] = true.into();
        config["mac"]["public_key"] = STANDARD.encode([1; 32]).into();
        config["windows"][0]["enabled"] = true.into();
        config["windows"][0]["public_key"] = STANDARD.encode([2; 32]).into();
        for (name, value) in [
            ("feed_origin", serde_json::Value::Null),
            ("feed_origin", "https://updates.oink.hachiwii.com".into()),
            ("feed_origin", "http://updates.example.test".into()),
            ("feed_origin", "https://user@updates.example.test".into()),
            ("feed_origin", "https://updates.example.test/".into()),
            ("feed_origin", "https://updates.example.test/meldow/".into()),
            ("feed_origin", "https://updates.example.test/meldow/feed".into()),
            ("feed_origin", "https://updates.example.test/meldow?feed".into()),
            ("feed_origin", "https://updates.example.test/meldow#feed".into()),
            ("feed_origin", "https://updates.example.test/a/../meldow".into()),
            ("feed_origin", "https://updates.example.test/%6Deldow".into()),
            ("feed_origin", "https://updates.example.test:443/meldow".into()),
            ("repository", "oinkvm/oink".into()),
            ("repository", serde_json::Value::Null),
            ("product", "com.hachiwii.oink".into()),
        ] {
            let mut bad = config.clone();
            bad[name] = value;
            let raw = serde_json::to_vec(&bad).unwrap();
            assert!(matches!(mac_configured(&raw), Err(Error::NotConfigured)));
            assert!(matches!(windows_release(&raw), Err(Error::NotConfigured)));
            assert_eq!(local_configured(&raw).is_ok(), name != "product");
        }
    }
    #[test]
    fn raw_feed_is_bound_to_the_compiled_repository_and_test_branch() {
        let mut config = configured_fixture();
        let origin = "https://raw.githubusercontent.com/example/meldow/meldow-test-feed";
        config["feed_origin"] = origin.into();
        config["mac"]["enabled"] = true.into();
        config["mac"]["public_key"] = STANDARD.encode([1; 32]).into();
        config["windows"][0]["enabled"] = true.into();
        config["windows"][0]["public_key"] = STANDARD.encode([2; 32]).into();
        let raw = serde_json::to_vec(&config).unwrap();
        assert!(mac_configured(&raw).is_ok());
        assert_eq!(windows_release(&raw).unwrap().1, origin);
        for other in [
            "https://raw.githubusercontent.com",
            "https://raw.githubusercontent.com/example",
            "https://raw.githubusercontent.com/example/meldow/main",
            "https://raw.githubusercontent.com/other/meldow/meldow-test-feed",
            "https://raw.githubusercontent.com/example/other/meldow-test-feed",
            "https://raw.githubusercontent.com/example/meldow/path/../meldow-test-feed",
            "https://raw.githubusercontent.com/example/meldow/meldow-test-feed/",
            "https://raw.githubusercontent.com/example/meldow/meldow-test-feed?x",
            "https://raw.githubusercontent.com/example/meldow/meldow-test-feed#x",
        ] {
            config["feed_origin"] = other.into();
            let raw = serde_json::to_vec(&config).unwrap();
            assert!(matches!(mac_configured(&raw), Err(Error::NotConfigured)));
            assert!(matches!(windows_release(&raw), Err(Error::NotConfigured)));
        }
    }
    #[test]
    fn project_site_one_directory_below_its_host_is_a_complete_origin() {
        let mut config = configured_fixture();
        config["feed_origin"] = "https://example.github.io/meldow".into();
        config["mac"]["enabled"] = true.into();
        config["mac"]["public_key"] = STANDARD.encode([1; 32]).into();
        config["windows"][0]["enabled"] = true.into();
        config["windows"][0]["public_key"] = STANDARD.encode([2; 32]).into();
        let raw = serde_json::to_vec(&config).unwrap();
        assert!(mac_configured(&raw).is_ok());
        assert_eq!(windows_release(&raw).unwrap().1, "https://example.github.io/meldow");
    }
    #[test]
    fn local_packages_keep_pins_without_enabling_or_requiring_a_feed_key() {
        let mut config: serde_json::Value = serde_json::from_slice(CONFIG).unwrap();
        config["windows"][0]["enabled"] = false.into();
        config["windows"][0]["public_key"] = serde_json::Value::Null;
        config["windows"][0]["authenticode_spki_sha256"] = serde_json::json!(["a".repeat(64)]);
        let raw = serde_json::to_vec(&config).unwrap();
        assert!(matches!(windows_configured(&raw), Err(Error::NotConfigured)));
        assert_eq!(local_configured(&raw).unwrap().signer_spki_sha256, ["a".repeat(64)]);
        config["windows"][0]["authenticode_spki_sha256"] = serde_json::json!(["invalid"]);
        assert!(local_configured(&serde_json::to_vec(&config).unwrap()).is_err());
    }
    #[test]
    fn disabled_release_gates_are_independent_of_configured_keys() {
        let mut config = configured_fixture();
        config["mac"]["enabled"] = false.into();
        config["mac"]["public_key"] = STANDARD.encode([1; 32]).into();
        config["windows"][0]["enabled"] = false.into();
        config["windows"][0]["public_key"] = STANDARD.encode([2; 32]).into();
        let disabled = serde_json::to_vec(&config).unwrap();
        assert!(matches!(mac_configured(&disabled), Err(Error::NotConfigured)));
        assert!(matches!(windows_configured(&disabled), Err(Error::NotConfigured)));
    }
    #[test]
    fn each_platform_requires_enablement_and_its_own_roots() {
        for mac in [false, true] {
            for windows in [false, true] {
                let mut config = configured_fixture();
                config["mac"]["public_key"] = serde_json::Value::Null;
                config["windows"][0]["public_key"] = serde_json::Value::Null;
                config["windows"][0]["authenticode_spki_sha256"] = serde_json::json!([]);
                config["mac"]["enabled"] = mac.into();
                config["windows"][0]["enabled"] = windows.into();
                let empty = serde_json::to_vec(&config).unwrap();
                assert!(mac_configured(&empty).is_err());
                assert!(windows_configured(&empty).is_err());
                config["mac"]["public_key"] = STANDARD.encode([1; 32]).into();
                config["windows"][0]["public_key"] = STANDARD.encode([2; 32]).into();
                config["windows"][0]["authenticode_spki_sha256"] = serde_json::json!(["a".repeat(64)]);
                let roots = serde_json::to_vec(&config).unwrap();
                assert_eq!(mac_configured(&roots).is_ok(), mac);
                assert_eq!(windows_configured(&roots).is_ok(), windows);
            }
        }
    }
    #[test]
    fn windows_manifest_root_allows_unsigned_packages_and_validates_optional_pins() {
        let mut config = configured_fixture();
        config["windows"][0]["enabled"] = true.into();
        config["windows"][0]["public_key"] = STANDARD.encode([2; 32]).into();
        config["windows"][0]["authenticode_spki_sha256"] = serde_json::json!([]);
        assert!(
            windows_configured(&serde_json::to_vec(&config).unwrap())
                .unwrap()
                .signer_spki_sha256
                .is_empty()
        );
        for pin in ["", "garbage", &"A".repeat(64), &"a".repeat(63)] {
            config["windows"][0]["authenticode_spki_sha256"] = serde_json::json!([pin]);
            assert!(matches!(
                windows_configured(&serde_json::to_vec(&config).unwrap()),
                Err(Error::NotConfigured)
            ));
        }
    }
}
