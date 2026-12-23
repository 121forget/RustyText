//! Current-user Windows sign-in registration for RustyText.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::Path;

use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
use winreg::RegKey;

pub const ARG: &str = "--autostart";

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Apply the startup preference alongside the settings save. Restore the
/// previous value if the settings file could not be saved.
pub fn save_with_setting(
    enabled: bool,
    save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let run = match user.open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound && !enabled => return save(),
        Err(err) if err.kind() == ErrorKind::NotFound => user
            .create_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE)
            .map(|(key, _)| key)
            .map_err(registry_error)?,
        Err(err) => return Err(registry_error(err)),
    };
    let command = if enabled {
        let exe = std::env::current_exe().map_err(|err| format!("读取程序路径失败：{err}"))?;
        Some(startup_command(&exe))
    } else {
        None
    };
    save_with_entry(&run, crate::APP_NAME, command.as_ref(), save)
}

fn quoted_exe(exe: &Path) -> OsString {
    let mut command = OsString::from("\"");
    command.push(exe);
    command.push("\"");
    command
}

fn startup_command(exe: &Path) -> OsString {
    let mut command = quoted_exe(exe);
    command.push(" ");
    command.push(ARG);
    command
}

/// Keep an existing login entry quiet when the executable was replaced directly.
pub fn migrate_legacy_entry() -> Result<(), String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let run = match user.open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(registry_error(err)),
    };
    migrate_legacy_entry_in(&run, &std::env::current_exe().map_err(registry_error)?)
}

fn migrate_legacy_entry_in(run: &RegKey, exe: &Path) -> Result<(), String> {
    let current: OsString = match run.get_value(crate::APP_NAME) {
        Ok(value) => value,
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
            return Ok(());
        }
        Err(err) => return Err(registry_error(err)),
    };
    if current == quoted_exe(exe) {
        run.set_value(crate::APP_NAME, &startup_command(exe))
            .map_err(registry_error)?;
    }
    Ok(())
}

fn save_with_entry(
    run: &RegKey,
    value_name: &str,
    command: Option<&OsString>,
    save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let desired = command.map(|command| winreg::types::ToRegValue::to_reg_value(command));
    let previous = match run.get_raw_value(value_name) {
        Ok(value) => Some(value),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(registry_error(err)),
    };
    if desired == previous {
        return save();
    }
    match &desired {
        Some(value) => run.set_raw_value(value_name, value),
        None => run.delete_value(value_name),
    }
    .map_err(registry_error)?;

    if let Err(err) = save() {
        let restored = match &previous {
            Some(value) => run.set_raw_value(value_name, value),
            None => run.delete_value(value_name),
        };
        return match restored {
            Ok(()) => Err(err),
            Err(restore_err) => Err(format!("{err}。恢复原启动项失败：{restore_err}")),
        };
    }
    Ok(())
}

fn registry_error(err: io::Error) -> String {
    format!("无法更新 Windows 开机自启动项：{err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_entry_round_trips_and_failed_save_restores_previous_value() {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let test_key = format!(r"Software\RustyTextAutostartTest-{}", std::process::id());
        let (key, _) = user.create_subkey(&test_key).unwrap();
        let name = "RustyText";
        let command = startup_command(Path::new(r"D:\带 空格\RustyText\rustytext.exe"));
        let result = std::panic::catch_unwind(|| {
            assert_eq!(
                command,
                "\"D:\\带 空格\\RustyText\\rustytext.exe\" --autostart"
            );
            let exe = Path::new(r"D:\带 空格\RustyText\rustytext.exe");
            let other = quoted_exe(Path::new(r"D:\Other\rustytext.exe"));
            key.set_value(name, &other).unwrap();
            migrate_legacy_entry_in(&key, exe).unwrap();
            assert_eq!(key.get_value::<OsString, _>(name).unwrap(), other);
            key.set_value(name, &quoted_exe(exe)).unwrap();
            migrate_legacy_entry_in(&key, exe).unwrap();
            assert_eq!(key.get_value::<OsString, _>(name).unwrap(), command);

            save_with_entry(&key, name, Some(&command), || Ok(())).unwrap();
            assert_eq!(key.get_value::<OsString, _>(name).unwrap(), command);

            let bad_save = || Err("save failed".into());
            assert!(save_with_entry(&key, name, None, bad_save).is_err());
            assert_eq!(key.get_value::<OsString, _>(name).unwrap(), command);

            save_with_entry(&key, name, None, || Ok(())).unwrap();
            assert_eq!(
                key.get_raw_value(name).unwrap_err().kind(),
                ErrorKind::NotFound
            );
            assert!(save_with_entry(&key, name, Some(&command), bad_save).is_err());
            assert_eq!(
                key.get_raw_value(name).unwrap_err().kind(),
                ErrorKind::NotFound
            );
        });
        drop(key);
        user.delete_subkey(&test_key).unwrap();
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
    }
}
