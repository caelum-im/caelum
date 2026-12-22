//! Attaching, pasting, saving and opening files.

use std::path::PathBuf;

use anemo_core::{AttachmentKind, Member, Message};
use gpui::{Context, Window};

use super::AnemoApp;

impl AnemoApp {
    /// Lets the user pick a file to send to the open conversation.
    pub(super) fn attach(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.chat.read(cx).draft_key() else {
            return;
        };
        let picked = crate::pick_file(&self.hooks, "Attach", cx);
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not open the file: {e:#}"));
                            cx.notify();
                        });
                    });
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                if this.chat.read(cx).draft_key().as_ref() != Some(&target) {
                    this.chat.update(cx, |chat, cx| {
                        chat.set_notice("Chat changed. File not attached.".into(), cx)
                    });
                    return;
                }
                this.attach_paths(&[path], cx);
            });
        })
        .detach();
    }

    /// Puts files picked, dropped on the conversation or pasted into the
    /// composer over its text, to go when that is sent.
    pub(super) fn attach_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.chat.read(cx).draft_key().is_none() || self.open.editing.is_some() {
            return;
        }
        for path in paths.iter().filter(|p| anemo_core::fs::is_file(p)) {
            if !self.open.attached.contains(path) {
                self.open.attached.push(path.clone());
            }
        }
        cx.notify();
    }

    /// Sends the attached files. The last one takes `text` as its caption
    /// where the protocol has them; elsewhere it follows on its own.
    pub(super) fn send_attached(
        &mut self,
        text: String,
        mentions: Vec<Member>,
        cx: &mut Context<Self>,
    ) {
        let captions = self
            .chat
            .read(cx)
            .active()
            .is_some_and(|a| a.protocol.capabilities().captions);
        let mut files = std::mem::take(&mut self.open.attached);
        let last = match captions {
            true => files.pop(),
            false => None,
        };
        // Without captions, what is replied to waits for some text.
        let reply_to = match captions || !text.is_empty() {
            true => self.open.replying_to.take().map(|(id, _)| id),
            false => None,
        };
        self.chat.update(cx, |chat, _| {
            for path in files {
                chat.send_file(path, String::new(), None, Vec::new());
            }
            match last {
                Some(path) => chat.send_file(path, text, reply_to, mentions),
                None if text.is_empty() => {}
                None => chat.send_text(text, reply_to, mentions),
            }
        });
    }

    /// Attaches what Paste would put in the composer when it is a file or a
    /// picture rather than text. Returns whether it did.
    pub(super) fn paste_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        if self.open.editing.is_some() {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let mut paths = Vec::new();
        for entry in item.entries() {
            match entry {
                gpui::ClipboardEntry::ExternalPaths(external) => {
                    paths.extend(external.paths().iter().cloned());
                }
                gpui::ClipboardEntry::Image(image) => {
                    let dir = self.chat.read(cx).media_dir().join("pasted");
                    let name = format!(
                        "pasted-{}.{}",
                        chrono::Local::now().format("%Y%m%d-%H%M%S"),
                        image.format.extension()
                    );
                    let path = dir.join(name);
                    let written = anemo_core::fs::create_dir_all(&dir)
                        .and_then(|()| anemo_core::fs::write(&path, &image.bytes));
                    match written {
                        Ok(()) => paths.push(path),
                        Err(e) => self.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not paste the picture: {e}"));
                            cx.notify();
                        }),
                    }
                }
                gpui::ClipboardEntry::String(_) => {}
            }
        }
        if paths.is_empty() {
            return false;
        }
        self.attach_paths(&paths, cx);
        true
    }

    /// Asks where to save a message's attachment, then saves it there. On
    /// Android, where nothing asks, it goes to the downloads.
    pub(super) fn save(&mut self, message: &Message, cx: &mut Context<Self>) {
        let Some(attachment) = &message.attachment else {
            return;
        };
        if self.hooks.save_download.is_some() {
            let id = message.id.clone();
            let name = attachment.name.clone();
            self.chat.update(cx, |chat, cx| match chat.staging_path() {
                Ok(path) => {
                    self.downloads.insert(path.clone(), name);
                    chat.save_media(id, path);
                }
                Err(e) => {
                    chat.error = Some(format!("Could not save the file: {e}"));
                    cx.notify();
                }
            });
            return;
        }
        let directory = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .map(|home| {
                let downloads = home.join("Downloads");
                if downloads.is_dir() { downloads } else { home }
            })
            .unwrap_or_default();
        let Some(target) = self.chat.read(cx).draft_key() else {
            return;
        };
        let event_id = message.event_id.clone();
        let picked = cx.prompt_for_new_path(&directory, Some(&attachment.name));
        let id = message.id.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = picked.await {
                let _ = this.update(cx, |this, cx| {
                    this.chat.update(cx, |chat, cx| {
                        if chat.draft_key().as_ref() == Some(&target)
                            && event_id.as_ref().is_none_or(|event| {
                                chat.active_timeline().is_some_and(|t| {
                                    t.messages()
                                        .iter()
                                        .any(|m| m.id == id && m.event_id.as_ref() == Some(event))
                                })
                            })
                        {
                            chat.save_media(id, path);
                        } else {
                            chat.set_notice("Chat changed. File not saved.".into(), cx);
                        }
                    });
                });
            }
        })
        .detach();
    }

    /// A file is saved: tells the user, once on Android it is in the
    /// downloads.
    pub(super) fn saved(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.media_saved(&path, cx) {
            return;
        }
        let (Some(name), Some(publish)) = (
            self.downloads.remove(&path),
            self.hooks.save_download.clone(),
        ) else {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.chat
                .update(cx, |chat, cx| chat.set_notice(format!("Saved {name}"), cx));
            return;
        };
        let published = cx.background_executor().spawn(async move {
            let result = publish(&path, &name);
            let _ = anemo_core::fs::remove_file(&path);
            result.map(|place| format!("Saved {name} to {place}"))
        });
        cx.spawn(async move |this, cx| {
            let result = published.await;
            let _ = this.update(cx, |this, cx| {
                this.chat.update(cx, |chat, cx| match result {
                    Ok(notice) => chat.set_notice(notice, cx),
                    Err(e) => {
                        chat.error = Some(format!("Could not save the file: {e}"));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// Shows a picture or video over the window, or opens a video in
    /// another app where Anemo has no player.
    pub(super) fn open_attachment(
        &mut self,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picture = message
            .attachment
            .as_ref()
            .is_some_and(|a| a.kind == AttachmentKind::Image);
        if picture || self.hooks.video.is_some() {
            self.view_media(message, window, cx);
        } else {
            self.open_media(message, cx);
        }
    }
}
