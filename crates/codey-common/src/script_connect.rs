//! Commands copied from Settings to a server terminal. They carry no secret:
//! the installer sets up Codey on the server and guides the user through
//! signing in against the configured self-hosted `codey-server`.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Unix,
    Windows,
    Agent,
}

#[derive(Serialize, Deserialize)]
pub struct ScriptCommand {
    pub command: String,
}

pub fn command(platform: Platform) -> Result<ScriptCommand> {
    let base = crate::paths::configured_site_url().unwrap_or_else(crate::paths::server_cdn);
    command_for_base(platform, &base)
}

pub fn command_for_server(platform: Platform, server_url: Option<&str>) -> Result<ScriptCommand> {
    let base = server_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(crate::paths::configured_site_url)
        .unwrap_or_else(crate::paths::server_cdn);
    command_for_base(platform, &base)
}

fn command_for_base(platform: Platform, raw_base: &str) -> Result<ScriptCommand> {
    let parsed = url::Url::parse(raw_base)?;
    ensure!(
        matches!(parsed.scheme(), "https" | "http")
            && parsed.host().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "invalid installer server base URL"
    );
    let base = parsed.as_str().trim_end_matches('/');
    let is_legacy_cdn = base == crate::paths::DEFAULT_SERVER_CDN;
    let command = match platform {
        Platform::Unix => {
            let quote = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
            if is_legacy_cdn {
                let url = format!("{base}/scripts/headless-codeany/install.sh");
                format!("curl -fsSL {} | sh -s -- --login", quote(&url))
            } else {
                let url = format!("{base}/dl/install.sh");
                format!("curl -fsSL {} | CODEY_SITE_URL={} sh -s -- --login", quote(&url), quote(base))
            }
        }
        Platform::Windows => {
            if is_legacy_cdn {
                let url = format!("{base}/scripts/headless-codeany/install.ps1").replace('\'', "''");
                format!("& ([scriptblock]::Create((Invoke-RestMethod -ErrorAction Stop -Uri '{url}'))) -Login")
            } else {
                let url = format!("{base}/dl/install.ps1").replace('\'', "''");
                let srv = base.replace('\'', "''");
                format!("& ([scriptblock]::Create((Invoke-RestMethod -ErrorAction Stop -Uri '{url}'))) -Server '{srv}' -Login")
            }
        }
        Platform::Agent => {
            let skill_url = if is_legacy_cdn {
                format!("{base}/skills/headless-codeany/SKILL.md")
            } else {
                format!("{base}/dl/SKILL.md")
            };
            crate::i18n::tf(
                "Read and follow {url} to install and set up the Codey server on this machine, start the background service, and guide me through signing in.",
                &[("url", skill_url)],
            )
        }
    };
    Ok(ScriptCommand { command })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_hosted_install_commands_use_dl_endpoints_without_secrets() {
        let unix = command_for_server(Platform::Unix, Some("https://codey.example.com")).unwrap();
        assert!(unix.command.contains("https://codey.example.com/dl/install.sh"));
        assert!(unix.command.contains("CODEY_SITE_URL='https://codey.example.com'"));
        assert!(unix.command.contains("--login"));
        assert!(!unix.command.contains("account_id"));

        let win = command_for_server(Platform::Windows, Some("https://codey.example.com")).unwrap();
        assert!(win.command.contains("https://codey.example.com/dl/install.ps1"));
        assert!(win.command.contains("-Server 'https://codey.example.com'"));
        assert!(win.command.contains("-Login"));

        let agent = command_for_server(Platform::Agent, Some("https://codey.example.com")).unwrap();
        assert!(agent.command.contains("https://codey.example.com/dl/SKILL.md"));
        assert!(!agent.command.contains("account_id"));
    }
}
