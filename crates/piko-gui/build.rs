//! Compiles the resources of the frontend: the icons no system theme is sure to have.
//!
//! `glib-compile-resources` comes with GLib, which GTK needs anyway. `main` registers the
//! bundle, and the window adds its `icons` directory to the icon theme.

use std::error::Error;
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<(), Box<dyn Error>> {
    let data = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("data");
    let target = PathBuf::from(std::env::var("OUT_DIR")?).join("piko-gui.gresource");
    println!("cargo::rerun-if-changed=data/piko-gui.gresource.xml");
    println!("cargo::rerun-if-changed=data/icons/scalable");
    println!("cargo::rerun-if-changed=data/icons/org.manjaro.Piko.svg");
    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir")
        .arg(&data)
        .arg("--target")
        .arg(&target)
        .arg(data.join("piko-gui.gresource.xml"))
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("glib-compile-resources failed: {status}").into())
    }
}
