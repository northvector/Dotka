use super::*;
use std::fs;

#[test]
fn distinguishes_newer_same_older_and_unknown_versions() {
    let mut source = Source {
        repo: "a/b".into(),
        version: "v1.2.0-alpha.2".into(),
    };
    assert_eq!(available(&source, "v1.1.9"), Some(false));
    assert_eq!(available(&source, "1.2.0-alpha.2"), Some(false));
    assert_eq!(available(&source, "1.2.0-alpha.10"), Some(true));
    assert_eq!(available(&source, "1.2.0"), Some(true));
    assert_eq!(available(&source, "rolling"), None);
    source.version.clear();
    assert_eq!(available(&source, "1.2.0"), None);
}

#[test]
fn links_and_unlinks_without_writing_mod_files() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let mut config = Config::default();
    config.paths.mods_dir = base.join("mods");
    fs::create_dir(&config.paths.mods_dir).unwrap();
    let path = config.paths.mods_dir.join("Example.asi");
    fs::write(&path, b"user file").unwrap();

    link(
        base,
        &config,
        &path,
        Some("https://github.com/a/b".into()),
        "v1.0",
    )
    .unwrap();
    assert_eq!(
        list_with_sources(base, &config).updates[&path]
            .as_ref()
            .unwrap()
            .repo,
        "a/b"
    );
    assert_eq!(fs::read(&path).unwrap(), b"user file");
    let parked = super::super::set_enabled(&config, &path, false).unwrap();
    assert_eq!(
        list_with_sources(base, &config).updates[&parked]
            .as_ref()
            .unwrap()
            .version,
        "v1.0"
    );
    link(base, &config, &parked, None, "").unwrap();
    assert_eq!(list_with_sources(base, &config).updates[&parked], None);
    assert_eq!(fs::read(&parked).unwrap(), b"user file");
    assert_eq!(fs::read_dir(&config.paths.mods_dir).unwrap().count(), 1);
}

#[test]
fn bad_links_and_failed_checks_keep_the_original_record_and_file() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path();
    let mut config = Config::default();
    config.paths.mods_dir = base.join("mods");
    fs::create_dir(&config.paths.mods_dir)?;
    let path = config.paths.mods_dir.join("one.asi");
    fs::write(&path, b"original")?;
    let repo = "https://git.vodka.build/a/b";
    link(base, &config, &path, Some(repo.into()), "v1")?;
    let registry = base.join(REGISTRY);
    let original = fs::read(&registry)?;
    assert!(link(base, &config, &path, Some("http://wrong/a/b".into()), "v2").is_err());
    assert!(link(base, &config, &path, Some(repo.into()), "v2\tbad").is_err());
    assert_eq!(fs::read(&registry)?, original);
    let mut records = load(base)?;
    records.get_mut(&path).unwrap().repo = "https://other.org/a/b".into();
    save(base, &records)?;
    assert!(check(base, &config, path.clone()).is_err());
    assert_eq!(load(base)?, records);
    fs::write(&registry, b"{")?;
    assert!(list_with_sources(base, &config).updates.is_empty());
    assert!(link(base, &config, &path, None, "").is_err());
    assert_eq!(fs::read(&registry)?, b"{");
    assert_eq!(fs::read(&path)?, b"original");
    Ok(())
}
