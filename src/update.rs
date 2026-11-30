//! Whether a newer vigie is out (asked of GitHub at most twice a day), and `vigie update`.

use anyhow::Result;
use herdr_kit::update::{Cargo, Releases};
use std::process::Command;

pub const INSTALL: &str =
    "curl -LsSf https://github.com/gaspb/vigie/releases/latest/download/vigie-installer.sh | sh";

fn releases() -> Releases {
    Releases::new("vigie", "gaspb/vigie", env!("CARGO_PKG_VERSION"))
}

pub fn available() -> Option<String> {
    releases().available()
}

/// Keeps `available` current; `VIGIE_NO_UPDATE_CHECK=1` turns it off.
pub fn watch() {
    releases().watch();
}

/// `vigie update`: the installer's updater (or cargo), then the panel and the engine follow.
pub fn run() -> Result<()> {
    let status = releases().update(Cargo::Registry("vigie"), INSTALL)?;
    anyhow::ensure!(status.success(), "the update failed");
    let exe = std::env::current_exe()?;
    let _ = Command::new(&exe).args(["serve", "--stop"]).status();
    Command::new(&exe).args(["setup", "herdr"]).status()?;
    Ok(())
}
