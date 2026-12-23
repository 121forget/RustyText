//! Local, declarative third-party extensions. No executables are loaded here.
use rustytext_core::extensions::{self, Item, Package};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

const LIMIT: usize = 32;

struct Installed {
    package: Package,
    enabled: bool,
}

#[derive(Clone)]
pub struct Info {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub recognitions: usize,
    pub actions: usize,
}

struct Store {
    root: PathBuf,
    packages: BTreeMap<String, Installed>,
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(extensions::MAX_PACKAGE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

impl Store {
    fn open(root: PathBuf) -> Self {
        let mut store = Self {
            root,
            packages: BTreeMap::new(),
        };
        if let Ok(entries) = fs::read_dir(&store.root) {
            for entry in entries.take(LIMIT * 4).flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("rtxext")
                    || !entry.file_type().is_ok_and(|kind| kind.is_file())
                {
                    continue;
                }
                let Ok(package) = read(&path).and_then(|b| extensions::parse(&b)) else {
                    continue;
                };
                if store.package_path(&package.id) != path {
                    continue;
                }
                let enabled = store
                    .marker(&package.id)
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_file());
                store
                    .packages
                    .insert(package.id.clone(), Installed { package, enabled });
                if store.packages.len() >= LIMIT {
                    break;
                }
            }
        }
        store
    }

    fn package_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.rtxext"))
    }
    fn marker(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.enabled"))
    }

    fn install(&mut self, bytes: &[u8]) -> Result<(), String> {
        let package = extensions::parse(bytes)?;
        if self.packages.len() >= LIMIT {
            return Err("第三方扩展数量已达上限".into());
        }
        let path = self.package_path(&package.id);
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    "同 ID 扩展已安装，请先卸载".into()
                } else {
                    e.to_string()
                }
            })?;
        let result = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = result {
            let _ = fs::remove_file(&path);
            return Err(e.to_string());
        }
        if let Err(e) = remove_marker(&self.marker(&package.id)) {
            let _ = fs::remove_file(&path);
            return Err(e.to_string());
        }
        self.packages.insert(
            package.id.clone(),
            Installed {
                package,
                enabled: false,
            },
        );
        Ok(())
    }

    fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let marker = self.marker(id);
        let item = self.packages.get_mut(id).ok_or("扩展未安装")?;
        if item.enabled == enabled {
            return Ok(());
        }
        if enabled {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(marker)
                .map_err(|e| e.to_string())?;
        } else {
            remove_marker(&marker).map_err(|e| e.to_string())?;
        }
        item.enabled = enabled;
        Ok(())
    }

    fn uninstall(&mut self, id: &str) -> Result<(), String> {
        self.set_enabled(id, false)?;
        fs::remove_file(self.package_path(id)).map_err(|e| e.to_string())?;
        self.packages.remove(id);
        Ok(())
    }

    fn find(&self, key: &str, action: bool) -> Option<&Item> {
        let prefix = if action {
            extensions::ACTION_PREFIX
        } else {
            extensions::CASE_PREFIX
        };
        let (id, _) = key.strip_prefix(prefix)?.split_once('/')?;
        let value = self.packages.get(id).filter(|p| p.enabled)?;
        let items = if action {
            &value.package.actions
        } else {
            &value.package.recognitions
        };
        items.iter().find(|item| item.key == key)
    }
}

fn remove_marker(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn store() -> MutexGuard<'static, Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            Mutex::new(Store::open(
                crate::app_data_dir().join("extensions").join("third-party"),
            ))
        })
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn install_file(path: &Path) -> Result<(), String> {
    // Keep the official editor jump format and installation path separate.
    let mut header = [0; 8];
    let official = File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && &header == b"RTXJUMP1";
    if official {
        return crate::editor_jump::install_file(path).map_err(|e| e.to_string());
    }
    store().install(&read(path)?)
}

pub fn installed() -> Vec<Info> {
    store()
        .packages
        .values()
        .map(|item| Info {
            id: item.package.id.clone(),
            name: item.package.name.clone(),
            version: item.package.version.clone(),
            enabled: item.enabled,
            recognitions: item.package.recognitions.len(),
            actions: item.package.actions.len(),
        })
        .collect()
}

pub fn choices(action: bool) -> Vec<(String, String)> {
    store()
        .packages
        .values()
        .filter(|p| p.enabled)
        .flat_map(|p| {
            let items = if action {
                &p.package.actions
            } else {
                &p.package.recognitions
            };
            items
                .iter()
                .map(|item| (item.key.clone(), item.name.clone()))
        })
        .collect()
}

pub fn set_enabled(id: &str, enabled: bool) -> Result<(), String> {
    store().set_enabled(id, enabled)
}
pub fn uninstall(id: &str) -> Result<(), String> {
    store().uninstall(id)
}
pub fn action_name(key: &str) -> Option<String> {
    Some(store().find(key, true)?.name.clone())
}
pub fn matches(key: &str, text: &str) -> bool {
    store()
        .find(key, false)
        .is_some_and(|item| item.matches(text))
}
pub fn transform(key: &str, text: &str) -> Option<(String, String)> {
    let store = store();
    let item = store.find(key, true)?;
    Some((item.name.clone(), item.transform(text)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::matcher::{MatcherSupport, ProgrammingLanguageResult};
    use rustytext_core::model::{ConfigFile, PredicateData, Rule};
    use rustytext_core::toolbar::{plan_delivery, DeliveryPlan};
    const SAMPLE: &[u8] = include_bytes!("../assets/ticket-number.rtxext");

    struct TestSupport<'a>(&'a Store);

    impl MatcherSupport for TestSupport<'_> {
        fn natural_language(&self, _: &str) -> Option<String> {
            None
        }
        fn programming_languages(&self, _: &str) -> Vec<ProgrammingLanguageResult> {
            Vec::new()
        }
        fn model_confidence(&self, _: &str, _: &str) -> Option<f64> {
            None
        }
        fn predicate_matches(&self, _: &str, _: &PredicateData) -> Option<bool> {
            None
        }
        fn extension_matches(&self, key: &str, text: &str) -> bool {
            self.0
                .find(key, false)
                .is_some_and(|item| item.matches(text))
        }
        fn extension_action_name(&self, key: &str) -> Option<String> {
            Some(self.0.find(key, true)?.name.clone())
        }
    }

    #[test]
    fn third_party_extension_lifecycle_persists_and_gates_contributions() {
        let root = std::env::temp_dir().join(format!(
            "rustytext-ext-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root).unwrap();
        let mut store = Store::open(root.clone());
        let id = "ticket-number";
        let case = "ext-case:ticket-number/ticket";
        let action = "ext-action:ticket-number/extract";
        store.install(SAMPLE).unwrap();
        assert!(store.install(SAMPLE).is_err());
        assert!(store.find(case, false).is_none());
        let mut config = ConfigFile::default();
        config.shortcuts.insert(
            "test".into(),
            rustytext_core::model::Shortcut {
                mode: rustytext_core::model::ExecutionMode::Toolbar,
                rules: vec![Rule {
                    case: case.into(),
                    action: action.into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let plan = |store: &Store, text: &str| {
            plan_delivery(&config, "test", text, "", &TestSupport(store))
        };
        assert!(matches!(plan(&store, "TASK-42"), DeliveryPlan::Skip(_)));
        store.set_enabled(id, true).unwrap();
        let mut store = Store::open(root.clone());
        let DeliveryPlan::Toolbar { entries, .. } = plan(&store, "TASK-42") else {
            panic!("enabled extension should contribute a toolbar entry");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, store.find(action, true).unwrap().name);
        assert!(matches!(plan(&store, "TASK-abc"), DeliveryPlan::Skip(_)));
        assert_eq!(
            store
                .find(action, true)
                .unwrap()
                .transform("TASK-42")
                .as_deref(),
            Some("42")
        );
        store.set_enabled(id, false).unwrap();
        assert!(matches!(plan(&store, "TASK-42"), DeliveryPlan::Skip(_)));
        assert!(Store::open(root.clone()).find(action, true).is_none());
        store.uninstall(id).unwrap();
        assert!(matches!(plan(&store, "TASK-42"), DeliveryPlan::Skip(_)));
        assert!(Store::open(root.clone()).packages.is_empty());
        fs::remove_dir(root).unwrap();
    }
}
