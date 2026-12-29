//! 登录启动只管理当前用户的 OddlyVoice 值。系统的启动应用禁用记录只读。
use std::io;
use std::path::{Path, PathBuf};
use winreg::{RegKey, enums::*};

const VALUE: &str = "OddlyVoice";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVAL: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const DISABLED: &str =
    "Windows 已禁用 OddlyVoice，请在「任务管理器 → 启动应用」中启用后重新打开此页";

struct Startup {
    root: RegKey,
    run: &'static str,
    approval: &'static str,
    exe: PathBuf,
}

fn optional<T>(result: io::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("无法访问 Windows 启动项（{e}）")),
    }
}

impl Startup {
    fn current() -> Result<Self, String> {
        Ok(Self {
            root: RegKey::predef(HKEY_CURRENT_USER),
            run: RUN,
            approval: APPROVAL,
            exe: std::env::current_exe().map_err(|e| format!("无法确定程序路径（{e}）"))?,
        })
    }

    fn check_approval(&self) -> Result<(), String> {
        let raw = optional(
            self.root
                .open_subkey(self.approval)
                .and_then(|k| k.get_raw_value(VALUE)),
        )?;
        // Windows 10/11 常见的已禁用状态。绝不改写 Explorer 的授权记录。
        if let Some(v) = raw
            && v.vtype == REG_BINARY
            && matches!(v.bytes.get(..4), Some([3 | 7, 0, 0, 0]))
        {
            return Err(DISABLED.into());
        }
        Ok(())
    }

    fn command(&self) -> Result<Option<String>, String> {
        optional(
            self.root
                .open_subkey(self.run)
                .and_then(|k| k.get_value(VALUE)),
        )
    }

    fn status(&self, repair: bool) -> Result<bool, String> {
        self.check_approval()?;
        let command = self.command()?;
        if let Some(cmd) = &command
            && matches_autostart_command(cmd, &self.exe)
            && self.exe.is_file()
        {
            return Ok(true);
        }
        if repair {
            self.set(true)?;
            return Ok(true);
        }
        if let Some(cmd) = &command {
            if matches_exe_path(cmd, &self.exe) {
                return Err("启动项缺少自启动参数，打开开关可更新为静默自启".into());
            }
            return Err("启动项未指向当前程序，打开开关可更新为当前路径".into());
        }
        Ok(false)
    }

    fn set(&self, enable: bool) -> Result<(), String> {
        if enable {
            self.check_approval()?;
            let path = self
                .exe
                .to_str()
                .filter(|_| self.exe.is_absolute() && self.exe.is_file())
                .ok_or("当前程序路径无效，请确认文件仍存在")?;
            let cmd = format!("\"{path}\" {}", crate::AUTOSTART_ARG);
            if cmd.encode_utf16().count() > 260 {
                return Err("启动命令超过 260 个字符，请将程序移到较短的路径".into());
            }
            self.root
                .create_subkey_with_flags(self.run, KEY_SET_VALUE)
                .and_then(|(key, _)| key.set_value(VALUE, &cmd))
                .map_err(|e| format!("无法写入 Windows 启动项（{e}）"))?;
            if self.command()?.as_ref() != Some(&cmd) {
                return Err("Windows 启动项写入后校验失败".into());
            }
        } else {
            optional(
                self.root
                    .open_subkey_with_flags(self.run, KEY_SET_VALUE)
                    .and_then(|k| k.delete_value(VALUE)),
            )?;
            if self.command()?.is_some() {
                return Err("Windows 启动项未能删除".into());
            }
        }
        Ok(())
    }
}

fn parse_command(command: &str) -> Option<(&str, &str)> {
    let s = command.trim();
    if let Some(rest) = s.strip_prefix('"') {
        let (path, tail) = rest.split_once('"')?;
        if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
            return None;
        }
        Some((path, tail.trim()))
    } else if let Some((path, tail)) = s.split_once(char::is_whitespace) {
        Some((path, tail.trim()))
    } else if !s.is_empty() {
        Some((s, ""))
    } else {
        None
    }
}

fn matches_exe_path(command: &str, exe: &Path) -> bool {
    let Some((path, _)) = parse_command(command) else {
        return false;
    };
    super::paths_equal_windows(Path::new(path), exe)
}

fn matches_autostart_command(command: &str, exe: &Path) -> bool {
    let Some((path, args)) = parse_command(command) else {
        return false;
    };
    args == crate::AUTOSTART_ARG && super::paths_equal_windows(Path::new(path), exe)
}

pub fn autostart_status() -> Result<bool, String> {
    Startup::current()?.status(false)
}

pub fn reconcile_autostart(requested: bool) -> Result<bool, String> {
    // 调试运行不应把正式版的启动路径改到 target/debug。
    Startup::current()?.status(requested && !cfg!(debug_assertions))
}

pub fn set_autostart_checked(enable: bool) -> Result<(), String> {
    Startup::current()?.set(enable)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_matches_the_quoted_executable_with_autostart_arg() {
        let exe = Path::new(r"C:\语音 输入\OddlyVoice.exe");
        assert!(matches_autostart_command(
            r#""c:\语音 输入\ODDLYVOICE.EXE" --autostart"#,
            exe
        ));
        assert!(!matches_autostart_command(
            r#""c:\语音 输入\ODDLYVOICE.EXE""#,
            exe
        ));
        assert!(matches_exe_path(r#""c:\语音 输入\ODDLYVOICE.EXE""#, exe));
        assert!(!matches_autostart_command(
            r#""C:\语音 输入\OddlyVoice.exe" --autostart -x"#,
            exe
        ));
        assert!(!matches_autostart_command(
            r#""C:\语音 输入\OddlyVoice.exe"--autostart"#,
            exe
        ));
        assert!(!matches_autostart_command(
            r"C:\语音 输入\OddlyVoice.exe --autostart",
            exe
        ));
        assert!(!matches_autostart_command(
            r#""C:\old.exe" --autostart"#,
            exe
        ));

        let simple = Path::new(r"C:\OddlyVoice\OddlyVoice.exe");
        assert!(matches_autostart_command(
            r"C:\OddlyVoice\OddlyVoice.exe --autostart",
            simple
        ));
    }

    #[test]
    fn isolated_registration_roundtrip_repairs_stale_path_and_respects_windows_disable() {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let name = format!(
            r"Software\OddlyVoiceTest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let (root, _) = user.create_subkey(&name).unwrap();
        let exe = std::env::current_exe().unwrap();
        let expected_cmd = format!("\"{}\" {}", exe.display(), crate::AUTOSTART_ARG);
        let key = Startup {
            root,
            run: "TestCommands",
            approval: "TestApproval",
            exe: exe.clone(),
        };
        assert!(!key.status(false).unwrap());
        key.set(false).unwrap();
        assert!(key.status(true).unwrap());
        assert_eq!(
            key.command().unwrap().as_deref(),
            Some(expected_cmd.as_str())
        );

        let (run, _) = key.root.create_subkey(key.run).unwrap();
        // 旧版本无 --autostart 参数的注册表项在 reconcile 时应自动升级补齐参数
        run.set_value(VALUE, &format!("\"{}\"", exe.display()))
            .unwrap();
        assert!(key.status(false).is_err());
        assert!(key.status(true).unwrap());
        assert_eq!(
            key.command().unwrap().as_deref(),
            Some(expected_cmd.as_str())
        );

        run.set_value(VALUE, &"old.exe").unwrap();
        assert!(key.status(false).is_err());
        assert!(key.status(true).unwrap());
        assert!(key.status(false).unwrap());
        let (approval, _) = key.root.create_subkey(key.approval).unwrap();
        approval
            .set_raw_value(
                VALUE,
                &winreg::RegValue {
                    vtype: REG_BINARY,
                    bytes: vec![3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].into(),
                },
            )
            .unwrap();
        assert_eq!(key.status(true).unwrap_err(), DISABLED);
        key.set(false).unwrap();
        assert!(key.set(true).is_err());
        assert_eq!(key.command().unwrap(), None);
        drop((run, approval));
        key.root.delete_subkey(key.run).unwrap();
        key.root.delete_subkey(key.approval).unwrap();
        drop(key);
        user.delete_subkey(name).unwrap();
    }
}
