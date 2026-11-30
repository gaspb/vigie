//! The herdr panel, carried by the binary so it always matches the engine it talks to.

use herdr_kit::herdr::{Installed, Mod, Program};

macro_rules! files {
    ($($path:literal),* $(,)?) => { &[$(($path, include_str!(concat!("../panel/", $path)))),*] };
}

pub const PANEL: Mod = Mod {
    name: "vigie",
    owner: "vigie",
    files: files!(
        "mod.json",
        "main.js",
        "api.js",
        "menu.js",
        "chart.js",
        "ask.js",
        "views.js",
        "logs.js",
        "alerts.js",
        "prefs.js",
        "deploys.js",
        "vigie.svg"
    ),
};

pub fn setup() -> anyhow::Result<()> {
    herdr_kit::herdr::setup(&Program {
        id: "vigie",
        name: "Clusters",
        icon_svg: include_str!("../assets/herdr-icon.svg"),
        tile: "#326ce5",
        matches: &["vigie"],
    })?;
    match PANEL.install()? {
        Installed::Written => {
            println!("installed the Clusters panel (herdr loads it live; Ctrl+Shift+P → Clusters)")
        }
        Installed::Unchanged => println!("the Clusters panel is up to date"),
        Installed::LeftAlone(why) => println!("left the Clusters panel alone: {why}"),
        Installed::NoHerdr => {}
    }
    Ok(())
}

// A file added to panel/ has to be added to the list above too.
#[cfg(test)]
mod tests {
    #[test]
    fn carries_every_panel_file() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("panel");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        on_disk.sort();
        let mut carried: Vec<String> = super::PANEL
            .files
            .iter()
            .map(|(p, _)| p.to_string())
            .collect();
        carried.sort();
        assert_eq!(on_disk, carried);
    }
}
