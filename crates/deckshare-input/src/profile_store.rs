//! Named controller profile persistence under ~/.config/deckshare/controller-profiles/.
use crate::model::ControllerProfile;
use anyhow::{Context, Result, ensure};
use deckshare_core::config::{AppPaths, atomic_write_private, ensure_private_dir};
use std::fs;

pub fn validate_profile_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 48
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "controller profile name must be 1..=48 ASCII alphanumeric, '-' or '_' characters"
    );
    Ok(())
}

pub fn list_profiles(paths: &AppPaths) -> Result<Vec<String>> {
    let mut names = vec!["default".to_owned()];
    if let Ok(entries) = fs::read_dir(&paths.controller_profiles_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "toml")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && stem != "default"
            {
                names.push(stem.to_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

pub fn load_profile(paths: &AppPaths, name: &str) -> Result<ControllerProfile> {
    validate_profile_name(name)?;
    let path = paths.controller_profiles_dir.join(format!("{name}.toml"));
    let text = match fs::read_to_string(&path) {
        Err(e) if name == "default" && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ControllerProfile::default());
        }
        result => result.with_context(|| format!("failed to read controller profile {}", path.display()))?,
    };
    let mut profile: ControllerProfile = toml::from_str(&text)
        .with_context(|| format!("failed to parse controller profile {}", path.display()))?;
    profile.name = name.to_owned();
    profile.validate()?;
    Ok(profile)
}

pub fn save_profile(paths: &AppPaths, profile: &ControllerProfile) -> Result<()> {
    validate_profile_name(&profile.name)?;
    profile.validate()?;
    ensure_private_dir(&paths.controller_profiles_dir)?;
    let path = paths
        .controller_profiles_dir
        .join(format!("{}.toml", profile.name));
    let body = toml::to_string_pretty(profile)?;
    let backup = path.with_extension("toml.pre-remap");
    if path.try_exists()? {
        let old = fs::read_to_string(&path)?;
        let doc: toml::Value = toml::from_str(&old)?;
        ensure!(doc.get("mapping_version").is_none_or(|v|v.as_integer()==Some(1)),
                "cannot overwrite newer controller profile");
        if doc.get("mapping_version").is_none() && !backup.try_exists()? {
            atomic_write_private(&backup, old.as_bytes(), 0o600)?;
        }
    }
    atomic_write_private(&path, body.as_bytes(), 0o600)
}

pub fn delete_profile(paths: &AppPaths, name: &str) -> Result<()> {
    validate_profile_name(name)?;
    ensure!(name != "default", "cannot delete the built-in `default` profile");
    let path = paths.controller_profiles_dir.join(format!("{name}.toml"));
    ensure!(path.exists(), "controller profile `{name}` does not exist");
    fs::remove_file(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SlotId, VirtualControllerModel};

    #[test]
    fn saves_lists_loads_and_deletes_profiles() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("deckshare-inp-{}-{stamp}", std::process::id()));
        let paths = AppPaths::from_root(dir.clone());
        paths.ensure_initialized().unwrap();

        assert_eq!(load_profile(&paths, "default").unwrap().name, "default");
        assert!(load_profile(&paths, "party-4p").is_err());
        let path = paths.controller_profiles_dir.join("default.toml");
        let legacy = "name = 'default'\n[slots.p1.button_overrides]\na = 304\n";
        fs::write(&path, legacy).unwrap();
        let migrated = load_profile(&paths,"default").unwrap();
        save_profile(&paths,&migrated).unwrap();
        save_profile(&paths,&migrated).unwrap();
        assert_eq!(fs::read_to_string(path.with_extension("toml.pre-remap")).unwrap(),legacy);
        assert_eq!(load_profile(&paths,"default").unwrap().slot(SlotId::P1).button_overrides.len(),1);
        let mut p = ControllerProfile::default();
        p.name = "party-4p".into();
        for s in [SlotId::P1, SlotId::P2, SlotId::P3, SlotId::P4] {
            let slot = p.slot_mut(s);
            slot.enabled = true;
            slot.virtual_model = VirtualControllerModel::JoyconLeft;
        }
        save_profile(&paths, &p).unwrap();

        let listed = list_profiles(&paths).unwrap();
        assert!(listed.contains(&"party-4p".to_owned()));
        let loaded = load_profile(&paths, "party-4p").unwrap();
        assert_eq!(loaded.enabled_slots().len(), 4);
        delete_profile(&paths, "party-4p").unwrap();

        assert!(load_profile(&paths, "party-4p").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
