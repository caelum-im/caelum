// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Going on without a window, and starting when the user signs in to the
//! computer. The first choice is kept in a file in the data directory, the
//! second is where the system looks for programs to start.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use caelum_ui::{RunningHooks, RunningState};
use serde::{Deserialize, Serialize};

use crate::tray::Tray;

/// Starts Caelum without its window, where it goes on without one.
pub const HIDDEN: &str = "--hidden";

const FILE: &str = "running.json";

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
struct Choices {
    after_close: bool,
    /// The user knows that closing the window does not quit.
    told: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Self {
            after_close: true,
            told: false,
        }
    }
}

/// The user's choices, saved whenever one changes.
struct Running {
    path: PathBuf,
    choices: Choices,
}

impl Running {
    fn load(root: &Path) -> Self {
        let path = root.join(FILE);
        let choices = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, choices }
    }

    fn save(&self) -> io::Result<()> {
        std::fs::write(&self.path, serde_json::to_vec(&self.choices)?)
    }

    /// The window closed: whether to tell the user that Caelum goes on.
    fn closed(&mut self) -> bool {
        if self.choices.told {
            return false;
        }
        self.choices.told = true;
        if let Err(e) = self.save() {
            log::warn!("saving that the user knows: {e}");
        }
        true
    }
}

/// The user's choices as the UI reads and changes them, with `tray` showing
/// while Caelum goes on without its window.
pub fn hooks(root: &Path, tray: Rc<Tray>) -> RunningHooks {
    let running = Rc::new(RefCell::new(Running::load(root)));
    tray.show(running.borrow().choices.after_close);
    let (read, write, closed) = (running.clone(), running.clone(), running);
    let shown = tray.clone();
    RunningHooks {
        state: Rc::new(move || RunningState {
            after_close: read.borrow().choices.after_close,
            at_login: at_login::is_on(),
            icon: cfg!(target_os = "macos") || shown.is_there(),
        }),
        set_after_close: Rc::new(move |on| {
            let mut running = write.borrow_mut();
            running.choices.after_close = on;
            // Whoever chooses knows.
            running.choices.told = true;
            tray.show(on);
            running.save().map_err(|e| e.to_string())
        }),
        set_at_login: Rc::new(|on| at_login::set(on).map_err(|e| e.to_string())),
        closed: Rc::new(move || closed.borrow_mut().closed()),
    }
}

/// An entry in the desktop's autostart directory.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod at_login {
    use std::io;
    use std::path::{Path, PathBuf};

    use caelum_core::app;

    fn entry() -> Option<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
        Some(
            config
                .join("autostart")
                .join(format!("{}.desktop", app().id)),
        )
    }

    pub fn is_on() -> bool {
        entry().is_some_and(|path| says_on(&path))
    }

    pub fn set(on: bool) -> io::Result<()> {
        let path = entry().ok_or_else(|| io::Error::other("this user has no home directory"))?;
        change(&path, on, &std::env::current_exe()?)
    }

    /// The desktop's own settings switch an entry off by hiding it.
    pub(super) fn says_on(path: &Path) -> bool {
        std::fs::read_to_string(path).is_ok_and(|entry| {
            !entry.lines().any(|line| {
                let line: String = line.split_whitespace().collect();
                line == "Hidden=true" || line == "X-GNOME-Autostart-enabled=false"
            })
        })
    }

    pub(super) fn change(path: &Path, on: bool, program: &Path) -> io::Result<()> {
        if !on {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let program = program
            .to_str()
            .ok_or_else(|| io::Error::other("the program is in a directory with an odd name"))?;
        std::fs::write(
            path,
            format!(
                "[Desktop Entry]\nType=Application\nName={}\nComment=Chat over {}\nExec={} {}\n\
                 Icon={}\nTerminal=false\n",
                app().name,
                app().protocol.label(),
                quoted(program),
                super::HIDDEN,
                app().id,
            ),
        )
    }

    /// A program's path as the `Exec` key takes it: quoted, with the
    /// characters escaped that mean something in quotes, once more for the
    /// key file, and a percent sign doubled.
    pub(super) fn quoted(program: &str) -> String {
        let mut out = String::from("\"");
        for c in program.chars() {
            match c {
                '\\' => out.push_str(r"\\\\"),
                '"' | '`' | '$' => {
                    out.push_str(r"\\");
                    out.push(c);
                }
                '%' => out.push_str("%%"),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    }
}

/// A launch agent of the user's.
#[cfg(target_os = "macos")]
mod at_login {
    use std::io;
    use std::path::PathBuf;

    use caelum_core::app;

    fn agent() -> Option<PathBuf> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        Some(home.join(format!("Library/LaunchAgents/{}.plist", app().id)))
    }

    pub fn is_on() -> bool {
        agent().is_some_and(|path| path.is_file())
    }

    pub fn set(on: bool) -> io::Result<()> {
        let path = agent().ok_or_else(|| io::Error::other("this user has no home directory"))?;
        if !on {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let program = std::env::current_exe()?.display().to_string();
        let program = program
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        std::fs::write(
            path,
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program}</string>
		<string>{}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#,
                app().id,
                super::HIDDEN,
            ),
        )
    }
}

/// The user's `Run` key in the registry.
#[cfg(windows)]
mod at_login {
    use std::io;

    use caelum_core::app;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    pub fn is_on() -> bool {
        windows_registry::CURRENT_USER
            .open(RUN)
            .and_then(|key| key.get_string(app().name))
            .is_ok()
    }

    pub fn set(on: bool) -> io::Result<()> {
        if !on && !is_on() {
            return Ok(());
        }
        let key = windows_registry::CURRENT_USER.create(RUN)?;
        if on {
            let program = std::env::current_exe()?;
            key.set_string(
                app().name,
                format!("\"{}\" {}", program.display(), super::HIDDEN),
            )?;
        } else {
            key.remove_value(app().name)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_kept_and_the_user_is_told_once() {
        let root = std::env::temp_dir().join(format!("caelum-running-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut running = Running::load(&root);
        assert!(running.choices.after_close);
        assert!(running.closed());
        assert!(!running.closed());
        running.choices.after_close = false;
        running.save().unwrap();
        let mut again = Running::load(&root);
        assert!(!again.choices.after_close);
        assert!(!again.closed());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn an_autostart_entry_comes_and_goes() {
        use at_login::{change, quoted, says_on};
        assert_eq!(quoted("/opt/a b/caelum"), r#""/opt/a b/caelum""#);
        assert_eq!(quoted(r#"/a%$"\"#), r#""/a%%\\$\\"\\\\""#);
        let root = std::env::temp_dir().join(format!("caelum-autostart-{}", std::process::id()));
        let path = root.join("autostart/caelum.desktop");
        change(&path, false, Path::new("/usr/bin/caelum")).unwrap();
        assert!(!says_on(&path));
        change(&path, true, Path::new("/usr/bin/caelum")).unwrap();
        assert!(says_on(&path));
        let entry = std::fs::read_to_string(&path).unwrap();
        assert!(entry.contains("\nExec=\"/usr/bin/caelum\" --hidden\n"));
        // Switched off in the desktop's settings.
        std::fs::write(&path, entry + "Hidden = true\n").unwrap();
        assert!(!says_on(&path));
        change(&path, false, Path::new("/usr/bin/caelum")).unwrap();
        assert!(!path.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
