//! Builder-owned Android shell for VectorCraft.
//!
//! Platform file operations use Android's Storage Access Framework (SAF). The Java
//! `VectorCraftActivity` runs the pickers, stages picked documents inside app-private storage and
//! remembers a save destination's URI; the Rust side reads staged paths with the standard file API,
//! writes bytes to them, and copies them back through ContentResolver. The upstream VectorCraft
//! crates remain unchanged.
//!
//! VectorCraft asks its host's [`craft::host::Files`] service for a picker; the Android
//! implementation launches the system picker through JNI and polls its answer each frame, then
//! writes Save bytes to the staged path and commits them through the picked document's URI.
//!
//! ARTCRAFT_VECTORCRAFT_SAF_BRIDGE_V1

use android_activity::AndroidApp;
use craft::ui::shell::embed::CloseDecision;
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JObject, JString, JValue},
};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use vectorcraft_engine::Session;
use vectorcraft_ui_egui::{Inbox, Services, VectorcraftApp};

// Shared with the generated launchers: brings the device's own system fonts into the egui fallback
// chain and makes them visible to the app's own font scanners (see templates/android/system_fonts.rs).
mod system_fonts;
mod gpu_fallback;
mod mcp_http;
mod mobile_text_bar;
// POPPIN_ANDROID_SHORTCUT_BAR_V1: the touch shortcut bar, the latched modifier keys and the
// Shortcuts panel (see the module's own docs).
mod shortcut_bar;
mod touch_gestures;

pub static CONTROL_TX: std::sync::Mutex<Option<std::sync::mpsc::Sender<vectorcraft_ui_egui::ControlRequest>>> = std::sync::Mutex::new(None);
pub static EGUI_CTX: std::sync::Mutex<Option<egui::Context>> = std::sync::Mutex::new(None);

/// Emitted at startup so the builder can confirm the bridge is present in the packaged `.so`.
const SAF_BRIDGE_MARKER: &str = "ARTCRAFT_VECTORCRAFT_SAF_BRIDGE_V1";

/// Emitted at startup so a device log (and the packaged `.so` strings) can confirm this shell —
/// including the Android modifier-key fix and immersive fullscreen — is the one that is running.
const ANDROID_SHELL_MARKER: &str = "ARTCRAFT_VECTORCRAFT_ANDROID_SHELL_V2_MODIFIERS_FULLSCREEN";

/// Cleared when the app shuts down, so a background watcher stops talking to the Activity.
///
/// Android releases the Activity's Java object as soon as the native thread returns, so a
/// watcher that kept asking it for files after that would call into a dead object. The flag is
/// cleared when the app is dropped, which happens before the native thread returns.
static ALIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

struct AndroidFileBridge {
    app: AndroidApp,
    vm: Arc<JavaVM>,
}

impl AndroidFileBridge {
    fn new(app: AndroidApp) -> Result<Self, String> {
        // AndroidApp owns the live VM pointer for the lifetime of the activity.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        Ok(Self {
            app,
            vm: Arc::new(vm),
        })
    }

    /// Keep the JavaVM and the AndroidApp cheap to clone into the platform-service closures.
    fn clone_for_services(&self) -> Self {
        Self {
            app: self.app.clone(),
            vm: self.vm.clone(),
        }
    }

    fn request_open(&self, id: u64, multiple: bool, mime: &str) -> Result<(), String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<()> {
                // AndroidApp returns an unowned global ref. Do not delete it when this wrapper drops.
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let mime = env.new_string(mime)?;
                let mime_obj = JObject::from(mime);
                env.call_method(
                    &*activity,
                    jni_str!("vcRequestOpen"),
                    jni_sig!("(JZLjava/lang/String;)V"),
                    &[
                        JValue::Long(id as i64),
                        JValue::Bool(multiple),
                        JValue::Object(&mime_obj),
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    fn request_save(&self, id: u64, name: &str, mime: &str) -> Result<(), String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<()> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let name = env.new_string(name)?;
                let name_obj = JObject::from(name);
                let mime = env.new_string(mime)?;
                let mime_obj = JObject::from(mime);
                env.call_method(
                    &*activity,
                    jni_str!("vcRequestSave"),
                    jni_sig!("(JLjava/lang/String;Ljava/lang/String;)V"),
                    &[
                        JValue::Long(id as i64),
                        JValue::Object(&name_obj),
                        JValue::Object(&mime_obj),
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    fn request_folder(&self, id: u64) -> Result<(), String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<()> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                env.call_method(
                    &*activity,
                    jni_str!("vcRequestFolder"),
                    jni_sig!("(J)V"),
                    &[JValue::Long(id as i64)],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    fn poll_result(&self) -> Result<Option<String>, String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let value = env
                    .call_method(
                        &*activity,
                        jni_str!("vcPollPickerResult"),
                        jni_sig!("()Ljava/lang/String;"),
                        &[],
                    )?
                    .l()?;
                if value.is_null() {
                    return Ok(None);
                }
                let value = JString::cast_local(env, value)?;
                let value: String = value.try_to_string(env)?;
                Ok(Some(value))
            })
            .map_err(|e| e.to_string())
    }

    /// Ask for one or more font files (File › Add Font File…).
    pub fn request_font_files(&self, id: u64, multiple: bool) -> Result<(), String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<()> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                env.call_method(
                    &*activity,
                    jni_str!("vcRequestFontFiles"),
                    jni_sig!("(JZ)V"),
                    &[JValue::Long(id as i64), JValue::Bool(multiple)],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    /// Ask for a folder of fonts (File › Add Font Folder…).
    pub fn request_font_folder(&self, id: u64) -> Result<(), String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<()> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                env.call_method(
                    &*activity,
                    jni_str!("vcRequestFontFolder"),
                    jni_sig!("(J)V"),
                    &[JValue::Long(id as i64)],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    /// The next finished font import, as the JSON the Activity queued.
    pub fn poll_fonts(&self) -> Result<Option<String>, String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let value = env
                    .call_method(
                        &*activity,
                        jni_str!("vcPollFonts"),
                        jni_sig!("()Ljava/lang/String;"),
                        &[],
                    )?
                    .l()?;
                if value.is_null() {
                    return Ok(None);
                }
                let value = JString::cast_local(env, value)?;
                let value: String = value.try_to_string(env)?;
                Ok(Some(value))
            })
            .map_err(|e| e.to_string())
    }

    /// Hand back the private path of one file the system asked this app to open (an
    /// `ACTION_VIEW`/`ACTION_SEND` it is registered for), or `None` when nothing is pending. Returns
    /// an error when the Activity has no intent host; the caller then stops asking.
    fn intent_poll(&self) -> Result<Option<String>, String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let value = match env.call_method(
                    &*activity,
                    jni_str!("intentPoll"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                ) {
                    Ok(value) => value.l()?,
                    Err(error) => {
                        // A missing `intentPoll` leaves a pending NoSuchMethodError on the shared
                        // JNI thread (the picker bridge uses it too); clear it before returning.
                        env.exception_clear();
                        return Err(error);
                    }
                };
                if value.is_null() {
                    return Ok(None);
                }
                let value = JString::cast_local(env, value)?;
                let value: String = value.try_to_string(env)?;
                Ok(Some(value))
            })
            .map_err(|e| e.to_string())
    }

    /// How many files the system (or a drop) handed us that the shell has not opened yet.
    /// Asked without taking anything off the queue, so the frame that opens the file still
    /// finds it there. The watcher's thread uses it to wake an idle app.
    fn intent_pending(&self) -> Result<usize, String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<usize> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let value = match env.call_method(
                    &*activity,
                    jni_str!("intentPending"),
                    jni_sig!("()I"),
                    &[],
                ) {
                    Ok(value) => value.i()?,
                    Err(error) => {
                        // A missing `intentPending` leaves a pending NoSuchMethodError on the shared
                        // JNI thread (which the SAF bridge also uses); clear it before returning.
                        env.exception_clear();
                        return Err(error);
                    }
                };
                Ok(value.max(0) as usize)
            })
            .map_err(|e| e.to_string())
    }

    fn files_dir(&self) -> Result<String, String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<String> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let value = env
                    .call_method(
                        &*activity,
                        jni_str!("vcFilesDir"),
                        jni_sig!("()Ljava/lang/String;"),
                        &[],
                    )?
                    .l()?;
                let value = JString::cast_local(env, value)?;
                let value: String = value.try_to_string(env)?;
                Ok(value)
            })
            .map_err(|e| e.to_string())
    }

    /// `NONE` for ordinary private paths, `OK` after committing a selected SAF destination, or
    /// `ERROR:<message>` when the Android provider refused the write.
    fn commit_if_mapped(&self, path: &str) -> Result<String, String> {
        self.vm
            .attach_current_thread(|env| -> jni::errors::Result<String> {
                let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                let path = env.new_string(path)?;
                let path_obj = JObject::from(path);
                let value = env
                    .call_method(
                        &*activity,
                        jni_str!("vcCommitIfMapped"),
                        jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                        &[JValue::Object(&path_obj)],
                    )?
                    .l()?;
                let value = JString::cast_local(env, value)?;
                let value: String = value.try_to_string(env)?;
                Ok(value)
            })
            .map_err(|e| e.to_string())
    }
}

/// The picker requests in flight and the answers Android has sent back.
struct PickWait {
    request: craft::host::PickRequest,
    bytes: Option<Vec<u8>>,
    answer: Option<craft::host::Picked>,
}

/// The Android Storage Access Framework as the app's [`craft::host::Files`] service: reads and
/// writes go to the staged paths in app-private storage, and picks show the system's own pickers.
struct SafFiles {
    bridge: AndroidFileBridge,
    next: AtomicU64,
    waiting: Mutex<std::collections::BTreeMap<craft::host::PickId, PickWait>>,
    last_folders: Mutex<HashMap<String, PathBuf>>,
}

impl SafFiles {
    fn new(bridge: AndroidFileBridge) -> Self {
        Self {
            bridge,
            next: AtomicU64::new(0),
            waiting: Mutex::new(std::collections::BTreeMap::new()),
            last_folders: Mutex::new(HashMap::new()),
        }
    }

    fn launch(&self, request: craft::host::PickRequest, bytes: Option<Vec<u8>>) -> craft::host::PickId {
        let id = craft::host::PickId(self.next.fetch_add(1, Ordering::Relaxed).wrapping_add(1));
        let mime = request
            .filters
            .first()
            .and_then(|filter| filter.extensions.first())
            .map(|ext| mime_for_extension(ext))
            .unwrap_or_else(|| "*/*".to_string());
        let launched = match request.kind {
            craft::host::PickKind::Open => self.bridge.request_open(id.0, false, &mime),
            craft::host::PickKind::OpenMany => self.bridge.request_open(id.0, true, "*/*"),
            craft::host::PickKind::Save => {
                let name = request
                    .file_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "Untitled.svg".to_string());
                let mime = save_mime_for_name(&name);
                self.bridge.request_save(id.0, &name, &mime)
            }
            craft::host::PickKind::Folder => self.bridge.request_folder(id.0),
        };
        let answer = launched.err().map(craft::host::Picked::Failed);
        self.waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id, PickWait { request, bytes, answer });
        id
    }

    /// Take every answer Android queued: a Save writes its staged bytes before it answers.
    fn poll(&self) {
        for _ in 0..8 {
            let raw = match self.bridge.poll_result() {
                Ok(Some(raw)) => raw,
                Ok(None) => break,
                Err(error) => {
                    log::error!("Android file picker polling failed: {error}");
                    break;
                }
            };
            let value: serde_json::Value = match serde_json::from_str(&raw) {
                Ok(value) => value,
                Err(error) => {
                    log::error!("Invalid Android picker result: {error}: {raw}");
                    continue;
                }
            };
            let Some(id) = value.get("id").and_then(serde_json::Value::as_u64) else {
                log::error!("Android picker result has no request id: {raw}");
                continue;
            };
            let id = craft::host::PickId(id);
            let mut waiting = self.waiting.lock().unwrap_or_else(|error| error.into_inner());
            let Some(wait) = waiting.get_mut(&id) else {
                log::warn!("Ignoring stale Android picker reply {}", id.0);
                continue;
            };
            let status = value
                .get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("error");
            let paths: Vec<PathBuf> = value
                .get("paths")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(PathBuf::from)
                .collect();
            let picked = match status {
                "cancel" => craft::host::Picked::Cancelled,
                "ok" => {
                    if let Some(path) = paths.first() {
                        if let Some(parent) = path.parent() {
                            self.last_folders
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .insert(wait.request.purpose.clone(), parent.to_path_buf());
                        }
                    }
                    if let Some(bytes) = wait.bytes.take() {
                        match paths.first() {
                            Some(path) => match write_mobile(&self.bridge, &path.to_string_lossy(), &bytes) {
                                Ok(()) => craft::host::Picked::Saved { path: path.clone(), file_type: None },
                                Err(error) => craft::host::Picked::Failed(error),
                            },
                            None => craft::host::Picked::Cancelled,
                        }
                    } else if matches!(wait.request.kind, craft::host::PickKind::Save) {
                        // A path-only Save pick (the save/export flows): the host contract answers
                        // Saved for every Save pick, and the flows read anything else as a
                        // cancellation — the picked 0-byte document would stay empty.
                        match paths.first() {
                            Some(path) => craft::host::Picked::Saved { path: path.clone(), file_type: None },
                            None => craft::host::Picked::Cancelled,
                        }
                    } else {
                        craft::host::Picked::Paths(paths)
                    }
                }
                _ => craft::host::Picked::Failed(
                    value
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("the Android file picker failed")
                        .to_string(),
                ),
            };
            wait.answer = Some(picked);
        }
    }
}

impl craft::host::Files for SafFiles {
    fn pick(&self, request: craft::host::PickRequest) -> craft::host::PickId {
        self.launch(request, None)
    }

    fn save(&self, request: craft::host::PickRequest, bytes: Vec<u8>) -> craft::host::PickId {
        self.launch(request, Some(bytes))
    }

    fn take_answer(&self, id: craft::host::PickId) -> Option<craft::host::Picked> {
        self.poll();
        let mut waiting = self.waiting.lock().unwrap_or_else(|error| error.into_inner());
        if waiting.get(&id).is_some_and(|wait| wait.answer.is_some()) {
            waiting.remove(&id).and_then(|wait| wait.answer)
        } else {
            None
        }
    }

    fn forget(&self, id: craft::host::PickId) {
        self.waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
    }

    fn pending_pick(&self) -> Option<craft::host::PendingPick> {
        self.waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .find(|wait| wait.answer.is_none())
            .map(|wait| craft::host::PendingPick { request: wait.request.clone(), sheet: false })
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>, craft::host::FileError> {
        fs::read(path).map_err(craft::host::FileError::from)
    }

    fn write(&self, path: &Path, bytes: &[u8], _intent: craft::host::WriteIntent) -> Result<bool, craft::host::FileError> {
        write_mobile(&self.bridge, &path.to_string_lossy(), bytes)
            .map(|()| false)
            .map_err(craft::host::FileError::Other)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn last_folder(&self, purpose: &str) -> Option<PathBuf> {
        self.last_folders
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(purpose)
            .cloned()
    }

    fn can_pick(&self) -> bool {
        true
    }

    fn browser_saves(&self) -> bool {
        false
    }
}

/// The MIME type for an extension, for the Android file pickers.
fn mime_for_name(name: &str) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    mime_for_extension(ext)
}

fn mime_for_extension(ext: &str) -> String {
    match ext.to_ascii_lowercase().as_str() {
        "svg" | "svgz" => "image/svg+xml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "tif" | "tiff" => "image/tiff",
        "bmp" => "image/bmp",
        "tga" => "image/x-tga",
        "psd" => "image/vnd.adobe.photoshop",
        "eps" | "ai" | "ait" => "application/postscript",
        "dxf" => "application/dxf",
        "txt" => "text/plain",
        "vectorcraft" | "vctemplate" => "application/octet-stream",
        _ => "*/*",
    }
    .to_string()
}

fn save_mime_for_name(name: &str) -> String {
    let mime = mime_for_name(name);
    if mime == "*/*" {
        "application/octet-stream".to_string()
    } else {
        mime
    }
}

/// Write `bytes` to `path` atomically, then copy them to the selected SAF document when `path` is staged.
fn write_mobile(bridge: &AndroidFileBridge, path: &str, bytes: &[u8]) -> Result<(), String> {
    let target = Path::new(path);
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let temporary = target.with_file_name(format!(
        ".{}.{}.tmp",
        target.file_name().and_then(|n| n.to_str()).unwrap_or("save"),
        std::process::id()
    ));
    let mut file = fs::File::create(&temporary)
        .map_err(|e| format!("Could not write {}: {e}", temporary.display()))?;
    std::io::Write::write_all(&mut file, bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&temporary);
            format!("Could not write {}: {e}", target.display())
        })?;
    drop(file);
    fs::rename(&temporary, target)
        .map_err(|e| {
            let _ = fs::remove_file(&temporary);
            format!("Could not replace {}: {e}", target.display())
        })?;
    match bridge.commit_if_mapped(path)? {
        state if state == "NONE" || state == "OK" => Ok(()),
        state if state.starts_with("ERROR:") => Err(state.trim_start_matches("ERROR:").to_owned()),
        state => Err(format!("Unexpected Android save result: {state}")),
    }
}

/// The app's private storage directory. Android exposes two: the internal one
/// (`/data/user/0/<pkg>/files`), which a file manager or a computer never sees, and the app-specific
/// external one (`/storage/emulated/0/Android/data/<pkg>/files`), which the user can reach over USB
/// or MTP without root. The external directory is preferred so the settings, autosaves and exported
/// documents are actually findable; the internal directory is the fallback for the rare device where
/// external storage is unmounted or unavailable.
fn migrate_dir_contents(src: &Path, dst: &Path) {
    if !src.is_dir() {
        return;
    }
    let _ = std::fs::create_dir_all(dst);
    if let Ok(entries) = std::fs::read_dir(src) {
        for entry in entries.flatten() {
            let src_path = entry.path();
            let file_name = entry.file_name();
            let dst_path = dst.join(file_name);
            if src_path.is_dir() {
                migrate_dir_contents(&src_path, &dst_path);
                let _ = std::fs::remove_dir(&src_path);
            } else if src_path.is_file() {
                if std::fs::rename(&src_path, &dst_path).is_err() {
                    if std::fs::copy(&src_path, &dst_path).is_ok() {
                        let _ = std::fs::remove_file(&src_path);
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_dir(src);
}

fn app_data_dir(app: &AndroidApp) -> Option<std::path::PathBuf> {
    if let Some(path) = app.external_data_path() {
        let s = path.to_string_lossy();
        if s.contains("/Android/data/") {
            let replaced = s.replace("/Android/data/", "/Android/media/");
            let media_path = std::path::PathBuf::from(replaced);
            let _ = std::fs::create_dir_all(&media_path);
            if path.exists() && path != media_path {
                migrate_dir_contents(&path, &media_path);
            }
            if let Some(parent) = path.parent() {
                if parent.exists() {
                    if let Ok(entries) = std::fs::read_dir(parent) {
                        for entry in entries.flatten() {
                            let ep = entry.path();
                            if ep != path {
                                if let Some(name) = ep.file_name() {
                                    let dst = media_path.join(name);
                                    if ep.is_dir() {
                                        migrate_dir_contents(&ep, &dst);
                                    } else {
                                        let _ = std::fs::rename(&ep, &dst);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return Some(media_path);
        }
        return Some(path);
    }
    app.internal_data_path()
}

/// Where the app keeps its settings, preferences and recent-file list: the app's private files
/// directory plus a `config` subfolder, which survives restarts and updates. The desktop app keeps
/// these in its per-user config folder and the web app in the browser; the Android shell has
/// neither, so it writes them here.
fn persist_dir(app: &AndroidApp) -> Option<std::path::PathBuf> {
    app_data_dir(app).map(|base| base.join("config"))
}

/// Point the platform path helpers at app-private storage before the app reads them, so anything
/// the app writes itself (autosave, recovery copies, caches) also lands there.
///
/// Only the settings and caches are set here, and only to the external app directory, so they stay
/// reachable over USB. `HOME` and `XDG_DATA_HOME` are left to
/// [`system_fonts::install_font_env`], which keeps them on internal storage: they are the roots the
/// apps' font scanners read, and the symlinks to `/system/fonts` they need can only be created
/// there (`/storage/emulated/0` refuses `symlink`).
#[allow(unused_unsafe)]
fn install_persist_env(app: &AndroidApp) {
    let Some(base) = app_data_dir(app) else { return };
    let config = base.join("config");
    let cache = base.join("cache");
    let _ = fs::create_dir_all(config.join(".config"));
    let _ = fs::create_dir_all(&cache);
    // SAFETY: `android_main` runs before the app starts any worker thread, so no other thread is
    // reading the environment here.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        let home = app.internal_data_path().unwrap_or_else(|| base.clone()).join("home");
        let _ = fs::create_dir_all(&home);
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_DATA_HOME", &base);
    }
    log::info!("settings directory: {}", config.display());
}

fn persist_read(dir: &Path, name: &str) -> Option<Vec<u8>> {
    fs::read(dir.join(name)).ok()
}

/// Ask the Activity whether the screen is below 600 dpi (phones) for the launch to apply the
/// app's own scale. Denser screens stay at Auto. Returns `None` when unreadable.
fn device_is_high_density(app: &AndroidApp) -> Option<bool> {
    // SAFETY: AndroidApp owns the live VM pointer for the lifetime of the activity.
    let jvm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
    let result = jvm.attach_current_thread(|env| -> jni::errors::Result<bool> {
        let activity = unsafe { env.as_cast_raw::<jni::objects::JObject>(&activity_raw)? };
        Ok(env
            .call_method(&*activity, jni_str!("isHighDensityDevice"), jni_sig!("()Z"), &[])?
            .z()?)
    });
    match result {
        Ok(is_dense) => Some(is_dense),
        Err(error) => {
            log::warn!("Could not determine the screen density: {error}");
            None
        }
    }
}

/// Write `bytes` to `dir/name` through a temporary file renamed over the old one, so a crash leaves
/// the old file or the new one whole, never a truncated one.
fn persist_write(dir: &Path, name: &str, bytes: &[u8]) {
    if let Err(error) = fs::create_dir_all(dir) {
        log::warn!("settings: {}: {error}", dir.display());
        return;
    }
    let path = dir.join(name);
    let temporary = path.with_extension("tmp");
    let written = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, &path));
    if let Err(error) = written {
        log::warn!("settings: {}: {error}", path.display());
    }
}

/// Whether the high-density UI scale should be applied to this launch, and the sidecar that
/// remembers that it was.
///
/// The scale belongs to the *device*, but `ui.json` belongs to the *user*: it is written on the
/// first launch and never revisited, so a screen that later stops being high-density (a foldable, an
/// external display, a display-size change) kept the old scale. The choice is remembered in its own
/// sidecar (`device_class`), so "first launch" means "the scale has not been set for this device
/// yet" and a user who changes the scale by hand keeps it: the sidecar already says it was applied,
/// so nothing is re-applied.
fn device_scale_pending(dir: &Path) -> bool {
    // Check only: the marker is written after persist_save, so a launch that dies in
    // between retries the bootstrap instead of losing the scale forever.
    !fs::read_to_string(dir.join("device_class")).ok().is_some_and(|saved| saved.trim().split(':').next() == Some(DEVICE_SCALE_MARKER))
}

/// The marker [`device_scale_pending`] looks for, with the scale it was written for in its name: a
/// new value is a new marker, so the bootstrap runs once more for devices that took an older one and
/// then never again. The file holds `<marker>:<value written>`.
const DEVICE_SCALE_MARKER: &str = "scaled-1.0";

/// The interface scale a phone starts at. The phone shell is sized in points meant to be dp
/// (48 dp targets), so 1.0 makes one point one dp. At 1.5 every target drew at 72 dp and the
/// viewport was only 327 points wide, too small for the rails.
const PHONE_UI_SCALE: f64 = 1.0;

/// The scale the `device_class` marker records this bootstrap writing, from `<marker>:<value>`.
fn recorded_scale(dir: &Path) -> Option<f64> {
    let saved = fs::read_to_string(dir.join("device_class")).ok()?;
    saved.trim().rsplit_once(':').and_then(|(_, value)| value.parse().ok())
}

/// The marker [`layout_pending`] looks for: the phone shell layout version this build installs.
const PHONE_LAYOUT_MARKER: &str = "shell-1";

/// Whether the phone layout is still to be installed for this device.
fn layout_pending(dir: &Path) -> bool {
    !fs::read_to_string(dir.join("shell_layout")).ok().is_some_and(|saved| saved.trim() == PHONE_LAYOUT_MARKER)
}

/// Whether the selection handles' size is still to be raised for this device, and the sidecar that
/// remembers it was: like the scale, it is written once and then left to the Size preference.
fn anchor_pending(dir: &Path) -> bool {
    !fs::read_to_string(dir.join("anchor_class")).ok().is_some_and(|saved| saved.trim() == "7")
}

/// Whether the Apple scheme is still to be chosen for this device, and the sidecar that remembers
/// it was. Like the scale, the choice belongs to the device but lives in the user's `ui.json`, so it
/// is written once and then left to the Preferences dialog.
fn scheme_pending(dir: &Path) -> bool {
    !fs::read_to_string(dir.join("theme_class")).ok().is_some_and(|saved| saved.trim() == "apple-black")
}

/// Read a saved `ui.json` leniently: a docking layout or hidden-panel entry this version cannot
/// read is dropped instead of discarding every setting (as the desktop app does).
fn decode_saved_prefs(bytes: &[u8]) -> Option<vectorcraft_ui_egui::UiState> {
    use serde_json::{Map, Value, json};

    fn recover(object: &mut Map<String, Value>, hidden_key: &str) {
        if let Some(layout) = object.get("docking")
            && serde_json::from_value::<vectorcraft_ui_egui::UiState>(json!({"docking": layout})).is_err()
        {
            object.remove("docking");
        }
        if let Some(hidden) = object.get_mut(hidden_key) {
            if let Value::Object(entries) = hidden {
                entries.retain(|panel, location| {
                    serde_json::from_value::<vectorcraft_ui_egui::UiState>(json!({"docking_hidden": {panel: location}})).is_ok()
                });
            } else {
                object.remove(hidden_key);
            }
        }
    }

    let mut value: Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object_mut()?;
    recover(object, "docking_hidden");
    if let Some(Value::Array(workspaces)) = object.get_mut("custom_workspaces") {
        for workspace in workspaces {
            if let Some(object) = workspace.as_object_mut() {
                recover(object, "dockingHidden");
            }
        }
    }
    serde_json::from_value(value).ok()
}

/// Load the saved UI state and engine preferences, as the desktop app does at startup.
fn persist_load(app: &mut VectorcraftApp, dir: &Path, recovery_dir: Option<std::path::PathBuf>) {
    if let Some(bytes) = persist_read(dir, "ui.json")
        && let Some(ui) = decode_saved_prefs(&bytes)
    {
        app.ui = ui.sanitized();
    }
    vectorcraft_ui_egui::prefs_dialog::restore(app);
    let recovery = recovery_dir.unwrap_or_else(|| dir.join("Data Recovery"));
    app.session.recovery.set_default_folder(Some(recovery.to_string_lossy().into_owned()));
}

/// Save the UI state and engine preferences, as the desktop app does on exit.
fn persist_save(app: &mut VectorcraftApp, dir: &Path) {
    let mut ui = app.ui.clone();
    ui.engine_prefs = app.session.prefs.to_json();
    if let Ok(bytes) = serde_json::to_vec_pretty(&ui) {
        persist_write(dir, "ui.json", &bytes);
    }
    if app.session.documents().iter().any(|doc| doc.is_dirty()) {
        vectorcraft_ui_egui::recovery::tick(app, 0.0);
        vectorcraft_ui_egui::recovery::tick(app, 1e9);
        vectorcraft_ui_egui::background::wait_all(app);
    }
}

/// Reconstruct egui's modifier state on Android.
///
/// winit's Android backend delivers `KeyboardInput` events but never emits `ModifiersChanged`
/// (it discards the `KeyEvent`'s meta state), so egui's modifier state stays empty and
/// `Ctrl`/`Alt` shortcuts are ignored while plain keys continue to work. Physical modifier keys
/// do arrive as `Event::Key` events (`Key::ControlLeft`, `Key::AltLeft`, ...), so we track them
/// and stamp the resulting state onto this frame's events. This mirrors `egui-winit`'s
/// `ModifiersChanged` handling and suppresses the text character that would otherwise be emitted
/// alongside a Ctrl/Command shortcut.
fn apply_android_modifiers(state: &mut egui::Modifiers, raw: &mut egui::RawInput) {
    let before = *state;
    let mut kept: Vec<egui::Event> = Vec::with_capacity(raw.events.len());
    for mut event in raw.events.drain(..) {
        match &mut event {
            egui::Event::ModifiersChanged(m) => {
                state.shift = m.shift;
                state.ctrl = m.ctrl;
                state.alt = m.alt;
                state.mac_cmd = m.mac_cmd;
                state.command = m.command || m.ctrl;
                kept.push(event);
            }
            egui::Event::Key {
                key,
                physical_key,
                pressed,
                modifiers,
                ..
            } => {
                let tracked = physical_key.unwrap_or(*key);
                match tracked {
                    egui::Key::ShiftLeft | egui::Key::ShiftRight => state.shift = *pressed,
                    egui::Key::ControlLeft | egui::Key::ControlRight => state.ctrl = *pressed,
                    egui::Key::AltLeft | egui::Key::AltRight => state.alt = *pressed,
                    _ => {}
                }
                state.mac_cmd = false;
                state.command = state.ctrl;
                if matches!(*key, egui::Key::Backspace | egui::Key::Delete) {
                    *modifiers = egui::Modifiers::default();
                } else {
                    modifiers.shift |= state.shift;
                    modifiers.ctrl |= state.ctrl;
                    modifiers.alt |= state.alt;
                    modifiers.command |= state.command;
                }
                kept.push(event);
            }
            egui::Event::PointerButton { modifiers, .. } => {
                modifiers.shift |= state.shift;
                modifiers.ctrl |= state.ctrl;
                modifiers.alt |= state.alt;
                modifiers.command |= state.command;
                kept.push(event);
            }
            egui::Event::MouseWheel { modifiers, .. } => {
                modifiers.shift |= state.shift;
                modifiers.ctrl |= state.ctrl;
                modifiers.alt |= state.alt;
                modifiers.command |= state.command;
                kept.push(event);
            }
            egui::Event::Text(_) if state.ctrl || state.command || state.mac_cmd => {
                // Suppress text emitted with a modifier chord.
            }
            egui::Event::WindowFocused(false) => {
                *state = egui::Modifiers::default();
                kept.push(event);
            }
            _ => kept.push(event),
        }
    }
    raw.events = kept;
    if *state != before {
        // `RawInput` has no modifier field in this egui version: `InputState.modifiers` is driven
        // purely by this event (plus its own per-event copies), so it must be emitted on change.
        raw.events.push(egui::Event::ModifiersChanged(*state));
    }
}

/// Read the Android system clipboard's text (empty when there is none).
fn android_clipboard_get(app: &AndroidApp) -> String {
    let app = app.clone();
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
    let result = vm.attach_current_thread(|env| -> jni::errors::Result<String> {
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
        let service = JObject::from(env.new_string("clipboard")?);
        let manager = env
            .call_method(
                &*activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&service)],
            )?
            .l()?;
        if manager.is_null() {
            return Ok(String::new());
        }
        let clip = env
            .call_method(
                &manager,
                jni_str!("getPrimaryClip"),
                jni_sig!("()Landroid/content/ClipData;"),
                &[],
            )?
            .l()?;
        if clip.is_null() {
            return Ok(String::new());
        }
        let count = env
            .call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?
            .i()?;
        if count <= 0 {
            return Ok(String::new());
        }
        let item = env
            .call_method(
                &clip,
                jni_str!("getItemAt"),
                jni_sig!("(I)Landroid/content/ClipData$Item;"),
                &[JValue::Int(0)],
            )?
            .l()?;
        if item.is_null() {
            return Ok(String::new());
        }
        let text = env
            .call_method(
                &item,
                jni_str!("getText"),
                jni_sig!("()Ljava/lang/CharSequence;"),
                &[],
            )?
            .l()?;
        let text = if !text.is_null() {
            text
        } else {
            env.call_method(
                &item,
                jni_str!("coerceToText"),
                jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
                &[JValue::Object(&*activity)],
            )?
            .l()?
        };
        if text.is_null() {
            return Ok(String::new());
        }
        let text = env
            .call_method(
                &text,
                jni_str!("toString"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        if text.is_null() {
            return Ok(String::new());
        }
        let text = JString::cast_local(env, text)?;
        Ok(text.try_to_string(env)?)
    });
    result.unwrap_or_else(|error| {
        log::error!("Could not read the Android clipboard: {error}");
        String::new()
    })
}

/// Write text to the Android system clipboard (`ClipboardManager`).
fn android_clipboard_set(app: &AndroidApp, text: &str) {
    let app = app.clone();
    let text = text.to_owned();
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
    let result = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
        let service = JObject::from(env.new_string("clipboard")?);
        let manager = env
            .call_method(
                &*activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&service)],
            )?
            .l()?;
        if manager.is_null() {
            return Ok(());
        }
        let text_obj = JObject::from(env.new_string(&text)?);
        let label = JObject::from(env.new_string("egui")?);
        let clip = env
            .call_static_method(
                jni_str!("android/content/ClipData"),
                jni_str!("newPlainText"),
                jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
                &[JValue::Object(&label), JValue::Object(&text_obj)],
            )?
            .l()?;
        if clip.is_null() {
            return Ok(());
        }
        env.call_method(
            &manager,
            jni_str!("setPrimaryClip"),
            jni_sig!("(Landroid/content/ClipData;)V"),
            &[JValue::Object(&clip)],
        )?;
        Ok(())
    });
    if let Err(error) = result {
        log::error!("Could not write the Android clipboard: {error}");
    }
}

fn services(bridge: AndroidFileBridge, inbox: Inbox) -> Services {
    let write_bridge = bridge.clone_for_services();
    let write_shared_bridge = bridge.clone_for_services();
    Services {
        // Files the system asked us to open (ACTION_VIEW/ACTION_SEND) are queued here and drained
        // by the app's own per-frame inbox, exactly like a document chosen in the picker.
        inbox: Some(inbox),
        // A staged document is an ordinary file in app-private storage.
        read: Some(Box::new(|path: &str| {
            fs::read(path).map_err(|e| format!("Could not read {path}: {e}"))
        })),
        write: Some(Box::new(move |path: &str, bytes: &[u8]| {
            write_mobile(&write_bridge, path, bytes)
        })),
        write_shared: Some(Arc::new(move |path: &str, bytes: &[u8]| {
            write_mobile(&write_shared_bridge, path, bytes)
        })),
        ..Services::default()
    }
}

#[allow(dead_code)]
/// Diff keyboard text into the edit egui understands.
fn ime_diff(prev: &str, now: &str) -> (usize, String, bool) {
    let common = prev.chars().zip(now.chars()).take_while(|(a, b)| a == b).count();
    let backspaces = prev.chars().count() - common;
    let added: String = now.chars().skip(common).collect();
    let enter = added.contains('\n');
    let insert: String = added.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    (backspaces, insert, enter)
}

#[allow(dead_code)]
fn ime_events(edit: &(usize, String, bool)) -> Vec<egui::Event> {
    let (backspaces, insert, enter) = edit.clone();
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let mut out: Vec<egui::Event> = Vec::with_capacity(backspaces + 2);
    for _ in 0..backspaces {
        out.push(key(egui::Key::Backspace));
    }
    if !insert.is_empty() {
        out.push(egui::Event::Text(insert));
    }
    if enter {
        out.push(key(egui::Key::Enter));
    }
    out
}

/// Whether something the user has to deal with first is open: a popup or a menu, a focused text
/// field's keyboard, or one of the window's dialogs.
///
/// The shell cannot see the app's own dialog state, so it asks the framework's window host that
/// the app's dialogs live in, through the same context.
fn something_open(ctx: &egui::Context) -> bool {
    // Before the first pass the window has no dialog host yet, and nothing can be open.
    if ctx.cumulative_pass_nr() == 0 {
        return false;
    }
    if ctx.any_popup_open() || ctx.egui_wants_keyboard_input() || vectorcraft_ui_egui::phone_shell::overlay_open() {
        return true;
    }
    craft::ui::shell::WindowDialogs::of(ctx, &craft::ui::runtime::env::WindowKey::main())
        .with(|host| host.shows_modal() || !host.open_dialogs().is_empty())
}

/// Map Android's system back button onto Escape.
///
/// winit's Android backend turns `KEYCODE_BACK` into `Key::BrowserBack`, which neither the app
/// nor egui acts on. Every app already treats Escape as "close the dialog / cancel / go back",
/// so the press is re-labelled as Escape before the app's UI sees it; the raw `BrowserBack` never
/// reaches the canvas.
fn map_android_back(raw: &mut egui::RawInput) -> bool {
    let mut pressed = false;
    for event in &mut raw.events {
        if let egui::Event::Key { key, pressed: is_pressed, .. } = event
            && *key == egui::Key::BrowserBack
        {
            *key = egui::Key::Escape;
            pressed |= *is_pressed;
        }
    }
    pressed
}

struct VectorCraftAndroidApp {
    inner: VectorcraftApp,
    bridge: AndroidFileBridge,
    ime_text: String,
    ime_stale: Option<String>,
    editing: bool,
    modifiers: egui::Modifiers,
    persist: Option<std::path::PathBuf>,
    persist_last: Option<std::time::Instant>,
    // Files the system asked us to open are staged by the Activity; this is the shared queue the
    // app's own inbox drains. `intent_warmup` skips the first couple of frames so the app has
    // finished its own start-up, and goes negative (stop polling) if the host has no intent bridge.
    intent_inbox: Inbox,
    intent_warmup: i64,
    // Staged working copies under media/ the app still refers to (see `staged_prune_tick`), and
    // when the one-time orphan sweep of the directory is due.
    staged_seen: Vec<String>,
    staged_sweep_at: Option<std::time::Instant>,
    last_system_theme: Option<egui::Theme>,
    /// A back press became an Escape this frame, and nothing was open when it came.
    back_pending: bool,
    /// The app agreed to close and the Activity is being finished.
    closing: bool,
    /// The app was asked to close and opened its own prompt; the next back press only dismisses it.
    close_asked: bool,
    _mcp: Option<mcp_http::Endpoint>,
}

/// Read the files the system asked this app to open (an `ACTION_VIEW`/`ACTION_SEND` it is registered
/// for) into the app's import inbox, exactly like a document chosen in the picker. Each staged path
/// is read once; a launcher without the intent host stops the poll after one error.
/// Watch for files the system (or another app's drop) handed the app while it was idle.
///
/// egui runs a frame only when something asks it to, so a file that arrives while the app sits
/// untouched would wait in the Activity's queue until the user happened to touch the screen. The
/// watcher asks the Activity how many files are waiting (without taking any of them) and asks
/// egui for a repaint when there is one, so the file opens on its own. The file itself is still
/// opened on the frame thread, in `drain_incoming`.
fn watch_incoming(bridge: &AndroidFileBridge, ctx: &egui::Context) {
    static WATCHER: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if WATCHER.set(()).is_err() {
        return;
    }
    let bridge = bridge.clone_for_services();
    let ctx = ctx.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        if !ALIVE.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        match bridge.intent_pending() {
            Ok(pending) if pending > 0 => ctx.request_repaint(),
            Ok(_) => {}
            Err(error) => {
                log::info!("Launcher does not report incoming files: {error}");
                break;
            }
        }
    });
}

fn drain_incoming(bridge: &AndroidFileBridge, inbox: &Inbox, warmup: &mut i64) {
    if *warmup > 0 {
        *warmup -= 1;
        return;
    }
    if *warmup < 0 {
        return;
    }
    for _ in 0..16 {
        match bridge.intent_poll() {
            Ok(Some(path)) => match fs::read(&path) {
                Ok(bytes) => {
                    let name = Path::new(&path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "imported-file".to_string());
                    log::info!("Opening the file the system handed the app: {path}");
                    inbox.lock().unwrap_or_else(|e| e.into_inner()).push((name, bytes));
                }
                Err(error) => log::error!("Could not read the incoming file {path}: {error}"),
            },
            Ok(None) => break,
            Err(error) => {
                log::info!("Launcher does not report incoming files: {error}");
                *warmup = -1;
                break;
            }
        }
    }
}

impl VectorCraftAndroidApp {
    /// The staged copy of a document, if `path` names one: a *direct* child of the app's own
    /// `media/` directory (see VectorCraftActivity.newStageFile). Anything else on the device is
    /// never touched.
    fn staged_media_file(&self, path: &str) -> Option<PathBuf> {
        let files = self.bridge.files_dir().ok()?;
        let media = Path::new(&files).join("media");
        let file = PathBuf::from(path);
        (file.parent() == Some(media.as_path())).then_some(file)
    }

    /// Delete every staged copy under `media/` that neither the recent list nor an open document
    /// refers to, sparing files written in the last minute (a document may be mid-import). This
    /// clears out copies orphaned before this pruning existed, or by an app killed mid-session.
    fn staged_sweep_orphans(bridge: &AndroidFileBridge, recent: &[String], open: &[String]) {
        let Ok(files) = bridge.files_dir() else { return };
        let media = Path::new(&files).join("media");
        let Ok(entries) = fs::read_dir(&media) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if recent.iter().any(|keep| Path::new(keep) == path.as_path())
                || open.iter().any(|keep| Path::new(keep) == path.as_path())
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let fresh = meta
                .modified()
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age < std::time::Duration::from_secs(60));
            if fresh {
                continue;
            }
            let name = path.to_string_lossy().into_owned();
            match fs::remove_file(&path) {
                Ok(()) => log::info!("deleted an orphaned staged copy: {name}"),
                Err(error) => log::warn!("could not delete the staged copy {name}: {error}"),
            }
        }
    }

    /// When an entry leaves the recent-files list (the list is cleared, an entry is removed with
    /// its ×, or it ages out of the capped list) and no open document is showing that file, its
    /// staged copy under `media/` is deleted: the document's original still lives at its SAF
    /// location. The `uri:` mapping in SharedPreferences is deliberately kept, so re-opening the
    /// same document reuses the same path and a later save still reaches the original. A delayed
    /// sweep of the whole directory clears out copies this diff never saw (an older session, or a
    /// crash); it runs once, half a minute after start, to let session restore finish first.
    fn staged_prune_tick(&mut self) {
        let current: Vec<String> = self.inner.ui.recent_files.clone();
        let open: Vec<String> = self
            .inner
            .session
            .documents()
            .iter()
            .filter_map(|doc| doc.path.clone())
            .collect::<Vec<_>>();
        for stale in self
            .staged_seen
            .iter()
            .filter(|path| !current.contains(*path) && !open.contains(*path))
        {
            let Some(file) = self.staged_media_file(stale) else { continue };
            match fs::remove_file(&file) {
                Ok(()) => log::info!("deleted the staged copy of a recent file the app let go: {stale}"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => log::warn!("could not delete the staged copy {stale}: {error}"),
            }
        }
        if self.staged_sweep_at.is_some_and(|at| std::time::Instant::now() >= at) {
            self.staged_sweep_at = None;
            Self::staged_sweep_orphans(&self.bridge, &current, &open);
        }
        self.staged_seen = current;
    }

    /// Save settings, preferences and the recent-files list, at most every two seconds. Android
    /// can kill a backgrounded app without a clean exit, so waiting for `on_exit` alone would lose
    /// whatever changed since the last write.
    fn persist_tick(&mut self) {
        let Some(dir) = self.persist.clone() else { return };
        let now = std::time::Instant::now();
        if self.persist_last.is_some_and(|last| now.duration_since(last) < std::time::Duration::from_secs(2)) {
            return;
        }
        self.persist_last = Some(now);
        persist_save(&mut self.inner, &dir);
    }

    /// Save now: the window lost focus (the app is being backgrounded) or it is exiting.
    fn persist_now(&mut self) {
        if let Some(dir) = self.persist.clone() {
            persist_save(&mut self.inner, &dir);
        }
    }

    /// Poll android-activity's IME text and turn changes into egui events.
    ///
    /// winit opens the soft keyboard for a focused text field but drops GameActivity's text
    /// events, so the shell drains the keyboard's own text state. While a field has focus the
    /// buffer is polled every frame and a change becomes Backspace/Text/Enter events.
    #[allow(dead_code)]
    fn poll_ime(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // A focused egui field, or text the app edits on its canvas: the canvas asks for the
        // keyboard through egui's IME output instead of focusing a field.
        let editing = ctx.egui_wants_keyboard_input() || ctx.output(|o| o.ime.is_some());
        if editing != self.editing && !(!editing && !ctx.input(|i| i.focused)) {
            self.editing = editing;
            if editing {
                self.bridge.app.set_ime_editor_info(
                    android_activity::input::InputType::TYPE_CLASS_TEXT
                        | android_activity::input::InputType::TYPE_TEXT_FLAG_MULTI_LINE,
                    android_activity::input::TextInputAction::None,
                    android_activity::input::ImeOptions::IME_FLAG_NO_FULLSCREEN,
                );
                self.bridge.app.set_text_input_state(android_activity::input::TextInputState {
                    text: String::new(),
                    selection: android_activity::input::TextSpan { start: 0, end: 0 },
                    compose_region: None,
                });
                let old = std::mem::take(&mut self.ime_text);
                self.ime_stale = if old.is_empty() { None } else { Some(old) };
                self.bridge.app.show_soft_input(false);
            } else {
                self.bridge.app.hide_soft_input(false);
            }
        }
        if self.editing {
            // The user tapped in the text again or pressed a key: if Android's back key had
            // dismissed the keyboard, bring it back. Escape is the back key itself.
            let interacted = raw.events.iter().any(|event| match event {
                egui::Event::PointerButton { pressed: true, .. } => true,
                egui::Event::Key { key, pressed: true, .. } => *key != egui::Key::Escape,
                _ => false,
            });
            if interacted {
                self.bridge.app.show_soft_input(false);
            }
            let now = self.bridge.app.text_input_state().text;
            if self.ime_stale.as_ref().is_some_and(|old| *old != now) {
                self.ime_stale = None;
            }
            if now != self.ime_text && self.ime_stale.is_none() {
                let prev = self.ime_text.clone();
                self.ime_text = now.clone();
                for event in ime_events(&ime_diff(&prev, &now)) {
                    raw.events.push(event);
                }
            }
            // GameActivity's text events don't wake the UI: keep a frame coming while typing.
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// Back with nothing open: let the app have the first word.
    ///
    /// The apps that guard against losing work ask first (`close_decision` opens their own
    /// "save before quitting?" prompt and holds), and only a close they agree to ends the
    /// Activity. The press that follows one of those prompts only dismisses it, so back does not
    /// ask again straight away.
    fn request_close(&mut self) {
        if self.closing {
            return;
        }
        if self.close_asked {
            self.close_asked = false;
            return;
        }
        log::info!("Android: back with nothing open, asking the app to close");
        if self.inner.close_decision() != CloseDecision::Close {
            self.close_asked = true;
            return;
        }
        self.finish_activity();
    }

    /// Finish the Activity, once: the app agreed to go.
    ///
    /// The settings are written first (the Activity may go before eframe reaches `on_exit`), then
    /// the finish runs on the Java main thread, as `lib/launcher_generator.py`'s `finish_activity`
    /// does for the generated launchers.
    fn finish_activity(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.persist_now();
        // The call borrows its receiver, so the closure gets its own handle rather than moving the
        // one the call is made on; `AndroidApp` is an `Arc`, so the clone is one reference count.
        let app = self.bridge.app.clone();
        self.bridge.app.run_on_java_main_thread(Box::new(move || {
            // SAFETY: AndroidApp owns the live VM pointer for the lifetime of the activity.
            let jvm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
            let result = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
                let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
                // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it
                // without taking ownership or attempting to delete the reference.
                let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                env.call_method(&*activity, jni_str!("finish"), jni_sig!("()V"), &[])?;
                Ok(())
            });
            if let Err(error) = result {
                log::error!("Could not finish the activity: {error}");
            }
        }));
    }
}

impl Drop for VectorCraftAndroidApp {
    fn drop(&mut self) {
        // The Activity is about to go: stop the watcher before the native thread returns.
        ALIVE.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

impl eframe::App for VectorCraftAndroidApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Ok(mut g) = EGUI_CTX.lock() {
            *g = Some(ctx.clone());
        }
        // Wake the app when a file the system handed us is waiting, then deliver it through the
        // same inbox.
        watch_incoming(&self.bridge, ctx);
        drain_incoming(&self.bridge, &self.intent_inbox, &mut self.intent_warmup);
        self.staged_prune_tick();
        // Sync appearance only when the Android system theme itself changes, so a user's
        // manual Brightness choice in Preferences is preserved across frames and launches.
        let sys_theme = egui_winit::system_theme::system_theme();
        if sys_theme != self.last_system_theme {
            self.last_system_theme = sys_theme;
            if let Some(theme) = sys_theme {
                let is_light = theme == egui::Theme::Light;
                let cur_is_light = matches!(
                    self.inner.ui.brightness,
                    vectorcraft_ui_egui::theme::Brightness::Light
                        | vectorcraft_ui_egui::theme::Brightness::MediumLight
                );
                if cur_is_light != is_light {
                    let b = if is_light {
                        vectorcraft_ui_egui::theme::Brightness::Light
                    } else {
                        vectorcraft_ui_egui::theme::Brightness::MediumDark
                    };
                    let _ = self.inner.session.execute(
                        "prefs.set",
                        &serde_json::json!({"key": "uiBrightness", "value": b.id()}),
                    );
                    self.inner.ui.brightness = b;
                }
            }
        }
        // A close the app asked for itself (File > Exit, the unsaved-work prompt's answer, a
        // finished save) has no window to close on Android, so it finishes the Activity.
        if !self.closing && ctx.input(|i| i.viewport().close_requested()) {
            self.finish_activity();
        }
        self.inner.tick(ctx);
        self.persist_tick();
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        mobile_text_bar::process_raw_input(ctx, raw);
        // The shortcut bar's overlay capsules are retired: the phone shell's action bar fills the
        // shell's bottom slot and reserves its own band, so nothing is painted over the app and no
        // tap has to be taken out of the stream.
        // VectorCraft handles native multi_touch & multi_tap via craft-libs.
        apply_android_modifiers(&mut self.modifiers, raw);
        if map_android_back(raw) {
            self.back_pending = !something_open(ctx);
        }
        vectorcraft_ui_egui::topbar_modifiers::apply_to_raw_input(&self.modifiers, raw);
        // The Shift/Ctrl/Alt buttons stand in for the soft keyboard: with a hardware
        // keyboard attached they are in the way.
        vectorcraft_ui_egui::topbar_modifiers::set_hardware_keyboard_connected(
            android_activity::hardware_keyboard_connected(),
        );
        if raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))) {
            self.persist_now();
        }
        self.inner.raw_input(ctx, raw);
        // The runtime's own input: the commands the last frame fired, the theme, the host and the
        // interface language. The hosts call this once per frame before egui reads the input.
        let latched = shortcut_bar::latched_mods(raw);
        let out = craft::ui::runtime::frame::take_output(ctx);
        let input = self.inner.frame_input(out).latched(latched);
        craft::ui::runtime::frame::set_input(ctx, input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        gpu_fallback::mark_ok();
        system_fonts::install_system_fonts(ui.ctx());
        // A bar tap queued its command last frame; it runs here, where the app can be borrowed.
        shortcut_bar::drain(&mut self.inner, ui.ctx());
        self.inner.ui(ui);
        mobile_text_bar::show_text_bar(ui.ctx());
        // A back press became an Escape in `raw_input_hook`, so the app has already closed what it
        // could: a dialog, a menu, a popup, a tool flyout or a gesture. Only a press that came
        // with nothing open means "leave", which the app may still refuse by asking first.
        if self.back_pending {
            self.back_pending = false;
            // Nothing kept it as a cancel, so it is not the canvas's either: take it out of the pass.
            let _ = ui.ctx().input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            self.request_close();
        }
    }

    fn on_exit(&mut self) {
        self.persist_now();
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(android_app: AndroidApp) {
    #[allow(unused_unsafe)]
    unsafe {
        std::env::set_var("RUST_BACKTRACE", "1");
        if let Some(path) = android_app.internal_data_path().or_else(|| android_app.external_data_path()) {
            let tmp = path.join("tmp");
            let _ = std::fs::create_dir_all(&tmp);
            std::env::set_var("TMPDIR", &tmp);
        }
    }
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("com.artcraft.vectorcraft"),
    );
    log::info!("{SAF_BRIDGE_MARKER} ready; {ANDROID_SHELL_MARKER}; {}; ARTCRAFT_ANDROID_NATIVE_IME_V1", shortcut_bar::SHORTCUT_BAR_MARKER);
    egui_winit::android_activity::set_activity(android_app.activity_as_ptr());
    egui_winit::android_activity::set_vm(android_app.vm_as_ptr());
    install_persist_env(&android_app);
    system_fonts::install_font_env(&android_app);
    let gpu_state_dir = android_app.internal_data_path().or_else(|| android_app.external_data_path()).unwrap_or_else(|| std::path::PathBuf::from("."));
    let bridge = match AndroidFileBridge::new(android_app.clone()) {
        Ok(bridge) => bridge,
        Err(error) => {
            log::error!("VectorCraft Android startup failed: {error}");
            return;
        }
    };
    if let Ok(dir) = bridge.files_dir() {
        log::info!("VectorCraft app-private storage: {dir}");
    }
    let intent_inbox: Inbox = Arc::new(Mutex::new(Vec::new()));
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VectorCraft")
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Wgpu,
        android_app: Some(android_app),
        ..Default::default()
    };
    options.wgpu_options.surface.desired_maximum_frame_latency = Some(2);
    let gpu_guard = gpu_fallback::configure_wgpu(&mut options, &gpu_state_dir);
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.instance_descriptor.flags = eframe::wgpu::InstanceFlags::empty();
        create.power_preference = eframe::wgpu::PowerPreference::HighPerformance;
        create.device_descriptor = std::sync::Arc::new(|adapter: &eframe::wgpu::Adapter| {
            let supported = adapter.limits();
            let base = if adapter.get_info().backend == eframe::wgpu::Backend::Gl {
                eframe::wgpu::Limits::downlevel_webgl2_defaults()
            } else {
                eframe::wgpu::Limits::default()
            };
            let base = base.or_worse_values_from(&supported);
            eframe::wgpu::DeviceDescriptor {
                label: Some("VectorCraft wgpu device"),
                required_limits: eframe::wgpu::Limits {
                    max_texture_dimension_2d: supported.max_texture_dimension_2d.min(8192),
                    max_buffer_size: supported.max_buffer_size,
                    ..base
                },
                ..Default::default()
            }
        });
    }
    let app_bridge = bridge.clone_for_services();
    let app_intent_inbox = intent_inbox.clone();
    let result = eframe::run_native(
        "VectorCraft",
        options,
        Box::new(move |cc| {
            if let Ok(mut g) = EGUI_CTX.lock() { *g = Some(cc.egui_ctx.clone()); }
            let mut app = VectorcraftApp::new(
                Session::new(),
                services(app_bridge.clone_for_services(), app_intent_inbox.clone()),
            );
            app.adopt_context(&cc.egui_ctx);
            // The framework runtime must be installed before the first pass: without it the
            // craft widgets never see the pointer, so most of the UI ignores taps. The Android
            // window is single and fullscreen, so no desktop window system is needed.
            let fonts = vectorcraft_ui_egui::configure_ui_fonts(&cc.egui_ctx, app.ui_language(), None);
            let spec = craft::ui::InstallSpec::new(
                craft::host::target::ShellInfo::current(),
                Arc::new(craft::window::system::NoWindows),
            )
            .app_id(vectorcraft_ui_egui::os_window::app_id());
            if let Err(error) = craft::ui::shell::embed::install(&cc.egui_ctx, spec, &fonts) {
                log::error!("VectorCraft Android runtime install failed: {error}");
            }
            // The app's files flow through the Android SAF bridge; install that service on the
            // app's host and on this window's context before the first pass.
            app.host = Arc::new(app.host.with_files(Arc::new(SafFiles::new(app_bridge.clone_for_services()))));
            craft::host::Host::clone(&app.host).install(&cc.egui_ctx);
            let (control_tx, control_rx) = std::sync::mpsc::channel();
            if let Ok(mut g) = CONTROL_TX.lock() { *g = Some(control_tx); }
            app = app.with_control(control_rx);
            let initial_system_theme = egui_winit::system_theme::system_theme();
            if initial_system_theme == Some(egui::Theme::Light) {
                app.ui.brightness = vectorcraft_ui_egui::theme::Brightness::Light;
            }
            let persist = persist_dir(&app_bridge.app);
            if let Some(dir) = &persist {
                // Load the saved settings *first*, so the device's default UI scale below is not
                // overwritten by `prefs_dialog::restore` (which rebuilds the prefs from the saved
                // state, or from the defaults when there is none).
                let recovery_dir = app_bridge.app.internal_data_path().map(|d| d.join("Data Recovery")); persist_load(&mut app, dir, recovery_dir);                persist_load(&mut app, dir, recovery_dir);
                // A phone gets the interface at its own size (100 %), not shrunk: the theme's type
                // scale and its 48-point touch targets are what the layout is built for, and at 75 %
                // a 48-point row lands at 36 points, below the 44-point minimum a finger needs.
                // Applied once (`device_class` sidecar), which covers a first launch and an upgrade
                // from a build without this bootstrap; a user who sets the scale by hand keeps it,
                // since the sidecar already says it was applied, and the Preferences slider still
                // reaches down to 75 % for anyone who wants the smaller interface back.
                // Only a value this bootstrap itself left behind is migrated. The marker records the
                // value it wrote, so a scale the user set by hand - which no longer matches it - is
                // never overwritten; a marker from an older build records nothing, and then only one
                // of the two defaults this bootstrap used to write counts as untouched.
                if device_is_high_density(&app_bridge.app) == Some(true) && device_scale_pending(dir) {
                    let stored = app.session.prefs.ui_scaling;
                    let ours = recorded_scale(dir);
                    let untouched = match ours {
                        Some(recorded) => (stored - recorded).abs() < 1e-6,
                        None => (stored - 0.75).abs() < 1e-6 || (stored - 1.0).abs() < 1e-6,
                    };
                    let written = if untouched {
                        let _ = app.session.execute("prefs.set", &serde_json::json!({"key": "uiScaling", "value": PHONE_UI_SCALE}));
                        persist_save(&mut app, dir);
                        PHONE_UI_SCALE
                    } else {
                        stored
                    };
                    persist_write(dir, "device_class", format!("{DEVICE_SCALE_MARKER}:{written}").as_bytes());
                }
                // The phone layout is saved state - the dock workspace, the status row and the hint
                // bar all come back from ui.json - so changing the defaults is not enough for a
                // device that has run an older build: it restores the old layout and never consults
                // them. Under its own versioned marker, this rebuilds the layout once, and a layout
                // he changes afterwards is his.
                if layout_pending(dir) {
                    vectorcraft_ui_egui::phone_shell::reset_layout(&mut app);
                    persist_save(&mut app, dir);
                    persist_write(dir, "shell_layout", PHONE_LAYOUT_MARKER.as_bytes());
                }
                // Selection handles at their largest: the side the app draws and hit-tests a corner
                // or side handle at is `size.handle.md + anchorSize - 3` (vectorcraft_tools::
                // box_handle_side), so 10 + 7 - 3 is a 14 dp square - a finger's width - instead of
                // the desktop 10. Only the default is moved; the Size pref still runs 1 to 7.
                if anchor_pending(dir) && app.session.prefs.anchor_size == 3 {
                    let _ = app.session.execute("prefs.set", &serde_json::json!({"key": "anchorSize", "value": 7}));
                    persist_save(&mut app, dir);
                    persist_write(dir, "anchor_class", b"7");
                }
                // The Apple Black scheme is this build's default on a phone: the stored preference
                // starts at "classic", which is already dark, so leaving it alone is what made the
                // theme look as if it had never been applied. Written once, under its own sidecar,
                // so a scheme he picks in Preferences afterwards is never overwritten.
                if scheme_pending(dir) && app.session.prefs.ui_color_scheme == "classic" {
                    let _ = app.session.execute("prefs.set", &serde_json::json!({"key": "uiColorScheme", "value": "apple-black"}));
                    persist_save(&mut app, dir);
                    persist_write(dir, "theme_class", b"apple-black");
                }
            }
            let _mcp = mcp_http::start_mcp_service(
                "VectorCraft".to_string(),
                "0.22.0".to_string(),
                Arc::new(|| ALIVE.load(Ordering::Relaxed)),
                app_data_dir(&app_bridge.app),
            );
            let app_clip = app_bridge.app.clone();
            mobile_text_bar::set_clipboard_getter(move || android_clipboard_get(&app_clip));
            let app_clip_set = app_bridge.app.clone();
            mobile_text_bar::set_clipboard_setter(move |text| android_clipboard_set(&app_clip_set, text));
            Ok(Box::new(VectorCraftAndroidApp {
                inner: app,
                bridge: app_bridge.clone_for_services(),
                ime_text: String::new(),
                ime_stale: None,
                editing: false,
                modifiers: egui::Modifiers::default(),
                persist,
                back_pending: false,
                closing: false,
                close_asked: false,
                persist_last: None,
                intent_inbox: app_intent_inbox.clone(),
                intent_warmup: 2,
                staged_seen: Vec::new(),
                staged_sweep_at: Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
                last_system_theme: initial_system_theme,
                _mcp,
            }))
        }),
    );
    if let Err(error) = result {
        log::error!("VectorCraft Android exited with an error: {error}");
        gpu_guard.record_error();
    }
}
