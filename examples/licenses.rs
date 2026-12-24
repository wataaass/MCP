//! The licenses of everything that ends up in the released programs.
//!
//! `cargo run --example licenses` prints THIRD-PARTY-LICENSES.txt; `-- --check` compares it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn main() {
    let report = report();
    if std::env::args().any(|a| a == "--check") {
        let saved = read(&Path::new(ROOT).join("THIRD-PARTY-LICENSES.txt"));
        assert!(saved == report, "THIRD-PARTY-LICENSES.txt is stale; see examples/licenses.rs");
        println!("ok: licenses");
    } else {
        print!("{report}");
    }
}

fn report() -> String {
    let metadata: Value = serde_json::from_str(&cargo(&["metadata", "--format-version", "1"])).unwrap();
    let packages: BTreeMap<_, _> = (metadata["packages"].as_array().unwrap().iter())
        .map(|p| ((p["name"].as_str().unwrap(), p["version"].as_str().unwrap()), p))
        .collect();
    let extra = files(&Path::new(ROOT).join("licenses"), &|name| name.ends_with(".txt"));

    let mut list = String::new();
    // Each text, without regard to line breaks, with its first form and its users.
    let mut texts: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut add = |user: String, text: String| {
        let key = text.split_whitespace().collect::<Vec<_>>().join(" ");
        match texts.iter_mut().find(|(k, ..)| *k == key) {
            Some((.., users)) if users.contains(&user) => {}
            Some((.., users)) => users.push(user),
            None => texts.push((key, text, vec![user])),
        }
    };
    for (name, version) in &used() {
        let package = packages[&(name.as_str(), version.as_str())];
        let license = package["license"].as_str().unwrap_or("see below");
        list += &format!("  {name} {version}: {license}\n");
        let folder = Path::new(package["manifest_path"].as_str().unwrap()).parent().unwrap();
        let found = files(folder, &is_license);
        let by_hand = extra.iter().any(|f| f.file_stem().unwrap() == name.as_str());
        assert!(!found.is_empty() || by_hand, "{name} has no license file; add licenses/{name}.txt");
        for file in found {
            add(format!("{name} {version}"), read(&file));
        }
    }
    for file in &extra {
        add(file.file_stem().unwrap().to_str().unwrap().to_owned(), read(file));
    }

    let mut out = format!(
        "resultlens includes the software below. Its own license is in LICENSE-MIT and LICENSE-APACHE.\n\
         The notices of the Rust standard library are in rust-standard-library.html.\n\n{list}\n"
    );
    for (_, text, users) in texts {
        let text: Vec<_> = text.lines().map(str::trim_end).collect();
        let line = "=".repeat(80);
        out += &format!("{line}\n{}\n{line}\n\n{}\n\n", users.join("\n"), text.join("\n").trim_matches('\n'));
    }
    out
}

/// The crates that are linked into a program for any of the released platforms.
fn used() -> BTreeSet<(String, String)> {
    let dist: toml::Value = toml::from_str(&read(&Path::new(ROOT).join("dist-workspace.toml"))).unwrap();
    let mut used = BTreeSet::new();
    for target in dist["dist"]["targets"].as_array().unwrap() {
        let target = target.as_str().unwrap();
        let kinds = "normal,no-proc-macro";
        for line in cargo(&["tree", "--target", target, "-e", kinds, "--prefix", "none", "-f", "{p}"]).lines()
        {
            if let Some((name, rest)) = line.split_once(" v")
                && name != env!("CARGO_PKG_NAME")
            {
                used.insert((name.to_owned(), rest.split(' ').next().unwrap().to_owned()));
            }
        }
    }
    used
}

fn is_license(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let code = [".rs", ".c", ".h", ".py"].iter().any(|end| name.ends_with(end));
    !code
        && ["licen", "unlicen", "copying", "copyright", "notice"].iter().any(|start| name.starts_with(start))
}

/// All files below a folder whose name fits, in a fixed order.
fn files(folder: &Path, fits: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    let mut found = Vec::new();
    for entry in entries {
        if entry.file_type().unwrap().is_dir() {
            found.extend(files(&entry.path(), fits));
        } else if fits(&entry.file_name().to_string_lossy()) {
            found.push(entry.path());
        }
    }
    found
}

fn read(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n")
}

fn cargo(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO")).args(args).arg("--locked").current_dir(ROOT).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}
