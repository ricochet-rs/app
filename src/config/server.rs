use super::section::{Field, SettingsSection, TableRead, TableWrite};
use toml_edit::{Table, TableLike, value};

/// The port ricochet serves on, the address people open it at, and the license it runs under.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerSettings {
    pub port: String,
    /// ricochet's `url`, which a server behind a reverse proxy sets to its public address, or empty for `localhost`.
    pub url: String,
    /// Whether this app reaches ricochet on an SSH host through an SSH tunnel, kept in `[desktop]`, which ricochet ignores.
    pub tunnel: bool,
    pub license_key: String,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            port: "6188".into(),
            url: String::new(),
            tunnel: false,
            license_key: String::new(),
        }
    }
}

impl ServerSettings {
    pub fn proxy_port(&self) -> Option<u16> {
        self.port
            .trimmed()
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
    }

    /// The public address entered, without a trailing slash, or `None` when ricochet serves `localhost`.
    pub fn public_url(&self) -> Option<String> {
        self.url
            .non_empty()
            .map(|url| url.trim_end_matches('/').to_owned())
    }
}

/// Whether `url` points at this computer, which the app writes itself when no public address is set.
fn is_local(url: &str) -> bool {
    let rest = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
        rest == *host
            || rest.starts_with(&format!("{host}:"))
            || rest.starts_with(&format!("{host}/"))
    })
}

impl SettingsSection for ServerSettings {
    fn from_table(table: &dyn TableLike) -> Self {
        let mut settings = Self::default();
        if let Some(saved) = table
            .child("network")
            .and_then(|network| network.int("proxy_port"))
        {
            settings.port = saved.to_string();
        }
        settings.url = table
            .string("url")
            .filter(|url| !is_local(url))
            .unwrap_or_default();
        settings.tunnel = table
            .child("desktop")
            .and_then(|desktop| desktop.boolean("ssh_tunnel"))
            .unwrap_or(false);
        settings.license_key = table
            .child("license")
            .and_then(|license| license.string("key"))
            .unwrap_or_default();
        settings
    }

    fn apply(&self, table: &mut Table) {
        if let Some(url) = self.public_url() {
            table.insert("url", value(url));
        }
        table
            .section("desktop")
            .set("ssh_tunnel", self.tunnel.then_some(true));
        table.remove_if_empty("desktop");
        table
            .section("license")
            .set("key", self.license_key.non_empty());
        table.remove_if_empty("license");
    }

    fn problem(&self) -> Option<String> {
        if self.proxy_port().is_none() {
            return Some("Port must be between 1 and 65535.".to_owned());
        }
        (self.url.non_empty().is_some() && !self.url.is_http_url()).then(|| {
            "Enter ricochet's URL with https:// or http://, such as https://ricochet.example.com."
                .to_owned()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use toml_edit::DocumentMut;

    fn read(text: &str) -> ServerSettings {
        ServerSettings::from_table(text.parse::<DocumentMut>().unwrap().as_table())
    }

    #[test]
    fn a_localhost_url_reads_as_no_public_address() {
        assert_eq!(read("url = \"http://localhost:6188\"").url, "");
        assert_eq!(
            read("url = \"https://ricochet.example.com\"").url,
            "https://ricochet.example.com"
        );
    }

    #[test]
    fn the_tunnel_lives_in_the_desktop_table() {
        let mut document = DocumentMut::new();
        let settings = ServerSettings {
            tunnel: true,
            url: "https://ricochet.example.com/".into(),
            ..ServerSettings::default()
        };
        settings.apply(document.as_table_mut());
        let text = document.to_string();
        assert!(text.contains("url = \"https://ricochet.example.com\""));
        assert!(text.contains("[desktop]\nssh_tunnel = true"));
        assert!(read(&text).tunnel);
        ServerSettings::default().apply(document.as_table_mut());
        assert!(!document.to_string().contains("desktop"));
    }
}
