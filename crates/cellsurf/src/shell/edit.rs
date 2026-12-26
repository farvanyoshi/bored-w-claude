//! Page content in the user's editor: the page's text, its code blocks, or
//! the text box that has the cursor, whose text then goes back into it.

use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::process::{Command, Stdio};

use super::Shell;

const SCRIPT: &str = include_str!("edit.js");

/// Editors obey "modelines" among a file's first and last lines, and the
/// text may be a page's: these keep it away from both.
const PAD: &str = "\n\n\n\n\n";

/// The most text read back from the editor.
const MAX_TEXT: u64 = 1 << 20;

pub(super) enum Edit {
    Page,
    Code,
    /// The box's text is asked for.
    Box,
    /// The new text is waiting for the box to be selected.
    Replace(String),
    Clear,
}

impl Shell {
    /// Ask the page for `what`; [`Shell::edit_answer`] goes on from there.
    pub(super) fn edit(&mut self, what: Edit) {
        let arg = match what {
            Edit::Page => "page",
            Edit::Code => "code",
            Edit::Box => "box",
            Edit::Replace(_) => "select",
            Edit::Clear => "clear",
        };
        let t = self.tab();
        let id = t.tab.eval_js(&format!("{SCRIPT}('{arg}')"));
        t.edit = Some((id, what));
    }

    pub(super) fn edit_answer(&mut self, what: Edit, answer: Result<String, String>) {
        let Ok(answer) = answer else {
            return self.flash_error("the editor needs scripts, which are off or failed here");
        };
        let one_line = answer.starts_with('2');
        let Some(text) = answer.strip_prefix(['1', '2']) else {
            return match what {
                Edit::Code => self.flash("no code blocks on this page"),
                Edit::Box => self.flash("no text box has the cursor"),
                Edit::Replace(new) => {
                    self.copy(&new);
                    self.flash_error("the text box is gone: your text is on the clipboard")
                }
                _ => self.flash_error("the text box is gone"),
            };
        };
        match what {
            Edit::Replace(new) => self.tab().tab.insert_text(&new),
            Edit::Clear => {}
            // (run from the main loop, not from within an event)
            _ => self.edit_job = Some((matches!(what, Edit::Box), one_line, text.to_string())),
        }
    }

    /// Hand the terminal to the editor and, for a text box, the result back
    /// to the page.
    pub(super) fn run_editor(&mut self, to_box: bool, one_line: bool, text: &str) {
        let teardown = self.renderer.teardown_bytes();
        self.session.borrow_mut().suspend(&teardown);
        let saved = in_editor(text);
        let resumed = self.session.borrow_mut().resume();
        if resumed.is_err() {
            self.quit = true;
            return;
        }
        self.on_resize();
        match saved {
            Err(e) => self.flash_error(format!("editor: {e}")),
            Ok(mut new) if to_box && new != text => {
                if one_line {
                    new = new.trim_end().replace('\n', " ");
                }
                let next = if new.is_empty() {
                    Edit::Clear
                } else {
                    Edit::Replace(new)
                };
                self.edit(next);
            }
            Ok(_) => {}
        }
    }
}

/// Run `$VISUAL`, `$EDITOR` or `vi` on `text`; what it saved, if it ended
/// well.
fn in_editor(text: &str) -> io::Result<String> {
    // a directory of its own, so that what the editor leaves beside the file
    // goes too
    let nanos = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("cellsurf-{}-{nanos}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let file = dir.join("page.txt");
    let saved = fs::write(&file, format!("{PAD}{text}\n{PAD}")).and_then(|()| {
        let editor = ["VISUAL", "EDITOR"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|v| !v.trim().is_empty()))
            .unwrap_or_else(|| "vi".into());
        let tty = fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/tty")?;
        // (through the shell, as git does, for `EDITOR="code -w"`)
        let mut child = Command::new("sh")
            .args(["-c", &format!("{editor} \"$@\""), "sh"])
            .arg(&file)
            .stdin(Stdio::from(tty.try_clone()?))
            .stdout(Stdio::from(tty.try_clone()?))
            .stderr(Stdio::from(tty))
            .spawn()?;
        // Ctrl+C is the editor's while it runs
        let status = ignoring_interrupts(|| child.wait())?;
        if !status.success() {
            return Err(io::Error::other(format!("{editor} failed ({status})")));
        }
        let mut saved = String::new();
        io::Read::read_to_string(
            &mut io::Read::take(fs::File::open(&file)?, MAX_TEXT),
            &mut saved,
        )?;
        let saved = saved.strip_prefix(PAD).unwrap_or(&saved);
        let saved = saved.strip_suffix(PAD).unwrap_or(saved);
        Ok(saved.strip_suffix('\n').unwrap_or(saved).to_string())
    });
    let _ = fs::remove_dir_all(&dir);
    saved
}

fn ignoring_interrupts<T>(f: impl FnOnce() -> T) -> T {
    let signals = [libc::SIGINT, libc::SIGQUIT];
    // SAFETY: an all-zero sigaction is a valid one, and the pointers are to
    // locals. What was there is put back.
    let old = signals.map(|s| unsafe {
        let mut ignore: libc::sigaction = std::mem::zeroed();
        ignore.sa_sigaction = libc::SIG_IGN;
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(s, &ignore, &mut old);
        old
    });
    let r = f();
    for (s, old) in signals.into_iter().zip(&old) {
        // SAFETY: as above.
        unsafe { libc::sigaction(s, old, std::ptr::null_mut()) };
    }
    r
}
