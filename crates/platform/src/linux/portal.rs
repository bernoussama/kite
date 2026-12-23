//! XDG desktop portal detection and restore-token storage, for compositors without
//! the wlr protocols.

use super::{config_dir, private};
use async_io::Timer;
use futures_util::future::{Either, select};
use kite_core::os::{PlatformError, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::Duration;
use zbus::zvariant::OwnedValue;

const TIMEOUT: Duration = Duration::from_millis(500);
const MAX_TOKEN: u64 = 4096;

/// Portal versions, or an error naming what is missing. Kite needs both ScreenCast and
/// RemoteDesktop.
pub fn probe() -> Result<String> {
    let probe = pin!(async {
        let bus = zbus::Connection::session().await?;
        let mut found = Vec::new();
        for name in ["ScreenCast", "RemoteDesktop"] {
            found.push((name, version(&bus, name).await.ok()));
        }
        Ok::<_, zbus::Error>(found)
    });
    let found = match zbus::block_on(select(probe, Timer::after(TIMEOUT))) {
        Either::Left((result, _)) => {
            result.map_err(|e| PlatformError::Unavailable(format!("portals: {e}")))?
        }
        Either::Right(_) => return Err(PlatformError::Timeout("portals".into())),
    };
    let describe = |(name, version): &(&str, Option<u32>)| match version {
        Some(v) => format!("{name} v{v}"),
        None => format!("{name} missing"),
    };
    let summary = found.iter().map(describe).collect::<Vec<_>>().join(", ");
    if found.iter().all(|(_, version)| version.is_some()) {
        Ok(summary)
    } else {
        Err(PlatformError::Unavailable(summary))
    }
}

async fn version(bus: &zbus::Connection, portal: &str) -> zbus::Result<u32> {
    let interface = format!("org.freedesktop.portal.{portal}");
    let reply = bus
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(interface.as_str(), "version"),
        )
        .await?;
    let version: OwnedValue = reply.body().deserialize()?;
    Ok(u32::try_from(version)?)
}

/// Tokens that let a portal session resume without asking the user again. Anyone
/// holding one can capture the screen, so they are kept owner-only.
pub struct RestoreTokens(PathBuf);

impl RestoreTokens {
    pub fn open() -> Result<Self> {
        let config = config_dir()?;
        private::ensure_dir(&config)?;
        Self::at(config.join("portal-restore"))
    }

    fn at(dir: PathBuf) -> Result<Self> {
        private::ensure_dir(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self, name: &str) -> Result<PathBuf> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if name.is_empty() || !name.chars().all(plain) {
            return Err(PlatformError::Refused(format!(
                "invalid token name {name:?}"
            )));
        }
        Ok(Path::new(&self.0).join(name))
    }

    pub fn save(&self, name: &str, token: &str) -> Result<()> {
        let mut file = private::open_write(&self.path(name)?)?;
        file.set_len(0)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    pub fn load(&self, name: &str) -> Result<Option<String>> {
        let Some(file) = private::optional(private::open_read(&self.path(name)?))? else {
            return Ok(None);
        };
        let mut token = String::new();
        file.take(MAX_TOKEN).read_to_string(&mut token)?;
        Ok(Some(token).filter(|t| !t.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn tokens_are_private_and_symlinks_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("portal-restore");
        let tokens = RestoreTokens::at(dir.clone()).unwrap();
        assert_eq!(tokens.load("screencast").unwrap(), None);
        tokens.save("screencast", "a-long-token").unwrap();
        tokens.save("screencast", "short").unwrap();
        assert_eq!(tokens.load("screencast").unwrap().as_deref(), Some("short"));
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dir), mode(&dir.join("screencast"))), (0o700, 0o600));

        let victim = root.path().join("victim");
        fs::write(&victim, "precious").unwrap();
        symlink(&victim, dir.join("link")).unwrap();
        assert!(matches!(
            tokens.save("link", "x"),
            Err(PlatformError::Refused(_))
        ));
        assert!(matches!(
            tokens.load("link"),
            Err(PlatformError::Refused(_))
        ));
        assert!(matches!(
            tokens.save("../victim", "x"),
            Err(PlatformError::Refused(_))
        ));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    }
}
