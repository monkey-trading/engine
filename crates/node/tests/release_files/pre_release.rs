//! The staging pre-release: `scripts/release-files.py --final --staging`, for a `-rc.N` tag.

use std::fs;
use std::path::Path;

use engine_node::NodeConfig;
use engine_verify::ReleaseManifest;

use super::{
    APPENDED, CODE, MEASUREMENT, ROOT, assembled, edit_line, environments, read, release_files, release_files_named,
    scratch, write,
};

/// A pre-release (`--final --staging`) ships staging's configurations and their manifest, never production's,
/// refuses a marker left in a staging configuration's own file, and ignores the markers of production's file
/// and of the appended genesis, which a plain tag refuses.
#[test]
fn a_staging_pre_release_refuses_staging_markers_only_and_ships_no_production() {
    let root = Path::new(ROOT);
    let out = scratch("pre-release");
    let written = release_files_named(root, &out, &["--final", "--staging"], MEASUREMENT, "v0.1.0-rc.1");
    assert!(written.status.success(), "{}", String::from_utf8_lossy(&written.stderr));
    let staging: Vec<String> = environments().into_iter().filter(|environment| environment != "production").collect();
    for file in ["production.toml", "release.toml"] {
        assert!(!out.join(file).exists(), "{file} is not part of a pre-release");
    }
    let manifest = ReleaseManifest::from_toml(&fs::read_to_string(out.join("release-staging.toml")).unwrap()).unwrap();
    assert_eq!(manifest.name, "v0.1.0-rc.1");
    assert_eq!(manifest.config_hashes.len(), staging.len(), "every staging configuration is pinned");
    for environment in &staging {
        let file = format!("{environment}.toml");
        let text = fs::read_to_string(out.join(&file)).unwrap();
        assert!(text == assembled(environment), "{file} is not its sections, the publishers and the genesis");
        let cfg = NodeConfig::load(&out.join(&file)).unwrap_or_else(|err| panic!("{file}: {err:#}"));
        assert_eq!(manifest.config_name(&cfg.file_sha256), Some(file.as_str()));
    }
    // A marker in a staging file refuses the pre-release, naming its line.
    let repo = scratch("pre-release-repo");
    for environment in environments() {
        let path = format!("config/release/{environment}.toml");
        write(&repo, &path, &read(&path));
    }
    for path in APPENDED {
        write(&repo, path, &read(path));
    }
    write(&repo, CODE, &read(CODE));
    // Markers in production's file and in the genesis pass a pre-release and refuse a plain tag.
    let production = repo.join("config/release/production.toml");
    let production_text = fs::read_to_string(&production).unwrap();
    fs::write(&production, edit_line(&production_text, "confirmations = ", |line| format!("{line} # OWNER"))).unwrap();
    let genesis = repo.join("config/production-genesis.toml");
    let genesis_text = fs::read_to_string(&genesis).unwrap();
    fs::write(&genesis, edit_line(&genesis_text, "house_total_cap_bps = ", |line| format!("{line} # OWNER"))).unwrap();
    let pre = release_files(&repo, &scratch("pre-release-ignored"), &["--final", "--staging"]);
    assert!(pre.status.success(), "{}", String::from_utf8_lossy(&pre.stderr));
    let plain = release_files(&repo, &scratch("pre-release-plain"), &["--final"]);
    assert!(!plain.status.success() && String::from_utf8_lossy(&plain.stderr).contains("production.toml:"));

    let path = repo.join("config/release/staging-b.toml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, edit_line(&text, "confirmations = ", |line| format!("{line} # OWNER"))).unwrap();
    let marked = release_files(&repo, &scratch("pre-release-marked"), &["--final", "--staging"]);
    assert!(!marked.status.success() && String::from_utf8_lossy(&marked.stderr).contains("staging-b.toml:"));
}
