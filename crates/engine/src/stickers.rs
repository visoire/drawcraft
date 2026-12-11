//! Sticker library commands: folders, renaming, moving, and sticker pack export and import.
//!
//! Stickers live in the user preferences (`saved_elements`, `sticker_folders`), so every change
//! here is saved with the preferences and synced like them. Built-in stickers cannot be changed.

use drawcraft_doc::{
    MAX_ELEMENT_NAME_LEN, MAX_SAVED_ELEMENTS, SavedElement, base64_encode_bytes,
    normalize_sticker_folder, sanitize_preset_id,
};
use drawcraft_format::{StickerPack, load_sticker_pack_bytes, save_sticker_pack_bytes};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::commands::{
    extract_binary_payload, invalid, parse_optional_params, parse_params, write_export_bytes,
};
use crate::{EngineError, Session};

/// Largest sticker pack read by `element.importPack`.
const MAX_IMPORT_PACK_BYTES: usize = drawcraft_format::sticker_pack::MAX_STICKER_PACK_BYTES;

/// Whether `path` is `folder` or below it, comparing whole segments without regard to case
/// (the same folding `normalize_sticker_folders_and_elements` uses).
fn is_in_folder(path: Option<&str>, folder: &str) -> bool {
    path.is_some_and(|p| {
        let mut segs = p.split('/');
        folder.split('/').all(|f| {
            segs.next()
                .is_some_and(|s| s.to_lowercase() == f.to_lowercase())
        })
    })
}

fn same_folder(a: &str, b: &str) -> bool {
    a.split('/').count() == b.split('/').count() && is_in_folder(Some(a), b)
}

fn has_folder(session: &Session, path: &str) -> bool {
    session
        .prefs
        .sticker_folders
        .iter()
        .any(|f| same_folder(f, path))
}

fn parent_folder(path: &str) -> Option<String> {
    path.rsplit_once('/').map(|(parent, _)| parent.to_string())
}

fn folder_param(id: &str, raw: &str) -> Result<String, EngineError> {
    normalize_sticker_folder(raw).ok_or_else(|| invalid(id, "folder name must not be empty"))
}

fn user_element_index(session: &Session, id: &str, raw_id: &str) -> Result<usize, EngineError> {
    let wanted = sanitize_preset_id(raw_id);
    if SavedElement::built_ins().iter().any(|b| b.id == wanted) {
        return Err(invalid(id, "built-in stickers cannot be changed"));
    }
    session
        .prefs
        .saved_elements
        .iter()
        .position(|e| e.id == wanted)
        .ok_or_else(|| invalid(id, format!("unknown sticker `{raw_id}`")))
}

/// Normalizes folders, persists the preferences and reports the library.
fn commit(session: &mut Session) -> Value {
    session.prefs = session.prefs.sanitized();
    let _ = session.save_prefs();
    session.bump_revision();
    json!({
        "folders": session.prefs.sticker_folders,
        "count": session.prefs.saved_elements.len(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderParams {
    path: String,
}

pub(crate) fn cmd_folder_create(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: FolderParams = parse_params(id, params)?;
    let path = folder_param(id, &p.path)?;
    let before = session.prefs.sticker_folders.len();
    session.prefs.sticker_folders.push(path.clone());
    let out = commit(session);
    if session.prefs.sticker_folders.len() == before && !has_folder(session, &path) {
        return Err(invalid(id, "sticker folder limit reached"));
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderRenameParams {
    from: String,
    to: String,
}

pub(crate) fn cmd_folder_rename(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: FolderRenameParams = parse_params(id, params)?;
    let from = folder_param(id, &p.from)?;
    let to = folder_param(id, &p.to)?;
    if !has_folder(session, &from) {
        return Err(invalid(id, format!("unknown sticker folder `{from}`")));
    }
    if is_in_folder(Some(&to), &from) && !same_folder(&to, &from) {
        return Err(invalid(id, "a folder cannot move into itself"));
    }
    let depth = from.split('/').count();
    let rename = |path: &str| -> String {
        // `path` is `from` or below it; keep the segments after `from`.
        let rest: Vec<&str> = path.split('/').skip(depth).collect();
        if rest.is_empty() {
            to.clone()
        } else {
            format!("{to}/{}", rest.join("/"))
        }
    };
    for folder in &mut session.prefs.sticker_folders {
        if is_in_folder(Some(folder), &from) {
            *folder = rename(folder);
        }
    }
    for element in &mut session.prefs.saved_elements {
        if is_in_folder(element.folder_path.as_deref(), &from)
            && let Some(path) = element.folder_path.as_deref()
        {
            element.folder_path = Some(rename(path));
        }
    }
    // A case-only rename must not merge back into the old spelling.
    session
        .prefs
        .sticker_folders
        .retain(|f| !is_in_folder(Some(f), &from) || is_in_folder(Some(f), &to));
    Ok(commit(session))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderDeleteParams {
    path: String,
    /// Delete the stickers inside too; by default they move to the parent folder.
    #[serde(default)]
    delete_stickers: bool,
}

pub(crate) fn cmd_folder_delete(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: FolderDeleteParams = parse_params(id, params)?;
    let path = folder_param(id, &p.path)?;
    if !has_folder(session, &path) {
        return Err(invalid(id, format!("unknown sticker folder `{path}`")));
    }
    let parent = parent_folder(&path);
    session
        .prefs
        .sticker_folders
        .retain(|f| !is_in_folder(Some(f), &path));
    let mut removed = 0usize;
    session.prefs.saved_elements.retain_mut(|element| {
        if !is_in_folder(element.folder_path.as_deref(), &path) {
            return true;
        }
        if p.delete_stickers {
            removed += 1;
            return false;
        }
        element.folder_path.clone_from(&parent);
        true
    });
    let mut out = commit(session);
    out["deletedStickers"] = json!(removed);
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameParams {
    id: String,
    name: String,
}

pub(crate) fn cmd_rename(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: RenameParams = parse_params(id, params)?;
    let index = user_element_index(session, id, &p.id)?;
    let name: String = p
        .name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_ELEMENT_NAME_LEN)
        .collect();
    if name.trim().is_empty() {
        return Err(invalid(id, "sticker name must not be empty"));
    }
    session.prefs.saved_elements[index].name = name.trim().to_string();
    let mut out = commit(session);
    out["name"] = json!(name.trim());
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetFolderParams {
    id: String,
    /// Target folder; `null` or missing moves the sticker to the top level.
    #[serde(default)]
    folder: Option<String>,
}

pub(crate) fn cmd_set_folder(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: SetFolderParams = parse_params(id, params)?;
    let index = user_element_index(session, id, &p.id)?;
    let folder = match p.folder.as_deref() {
        Some(raw) => Some(folder_param(id, raw)?),
        None => None,
    };
    session.prefs.saved_elements[index].folder_path = folder;
    Ok(commit(session))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportPackParams {
    path: Option<String>,
    in_memory: Option<bool>,
    /// Only these stickers; otherwise all stickers (of `folder`, when given).
    ids: Option<Vec<String>>,
    /// Only stickers in this folder and its subfolders.
    folder: Option<String>,
    /// Shown to whoever imports the pack.
    source_name: Option<String>,
}

pub(crate) fn cmd_export_pack(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: ExportPackParams = parse_optional_params(id, params)?;
    let folder = match p.folder.as_deref() {
        Some(raw) => Some(folder_param(id, raw)?),
        None => None,
    };
    let wanted: Option<Vec<String>> = p
        .ids
        .as_ref()
        .map(|ids| ids.iter().map(|raw| sanitize_preset_id(raw)).collect());
    let elements: Vec<SavedElement> = session
        .prefs
        .saved_elements
        .iter()
        .filter(|e| wanted.as_ref().is_none_or(|ids| ids.contains(&e.id)))
        .filter(|e| {
            folder
                .as_deref()
                .is_none_or(|f| is_in_folder(e.folder_path.as_deref(), f))
        })
        .cloned()
        .collect();
    if elements.is_empty() {
        return Err(invalid(id, "no stickers to export"));
    }
    let folders = session
        .prefs
        .sticker_folders
        .iter()
        .filter(|f| {
            folder
                .as_deref()
                .is_none_or(|root| is_in_folder(Some(f), root))
        })
        .cloned()
        .collect();
    let pack = StickerPack {
        exported_at_ms: drawcraft_sync_protocol::now_unix_ms(),
        source_name: p.source_name.unwrap_or_default(),
        elements,
        folders,
    };
    let bytes = save_sticker_pack_bytes(&pack)
        .map_err(|err| invalid(id, format!("export failed: {err}")))?;
    let count = pack.elements.len();
    if p.in_memory == Some(true) {
        return Ok(json!({
            "bytes": bytes.len(),
            "count": count,
            "base64_bytes": base64_encode_bytes(&bytes),
        }));
    }
    let written = write_export_bytes(id, p.path.as_deref(), &bytes)?;
    Ok(json!({ "path": written, "bytes": bytes.len(), "count": count }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportPackParams {
    path: Option<String>,
    bytes: Option<Vec<u8>>,
    base64_bytes: Option<String>,
}

/// Compares stickers by content, ignoring id and folder.
fn same_sticker(a: &SavedElement, b: &SavedElement) -> bool {
    a.name == b.name
        && a.width == b.width
        && a.height == b.height
        && a.strokes == b.strokes
        && a.shapes == b.shapes
        && a.texts == b.texts
        && a.images == b.images
}

pub(crate) fn cmd_import_pack(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: ImportPackParams = parse_params(id, params)?;
    let raw = extract_binary_payload(
        id,
        p.path.as_deref(),
        p.bytes.as_deref(),
        p.base64_bytes.as_deref(),
        Some(MAX_IMPORT_PACK_BYTES),
    )?;
    let pack = load_sticker_pack_bytes(&raw)
        .map_err(|err| invalid(id, format!("not a valid sticker pack: {err}")))?;
    let mut imported = 0usize;
    let mut duplicates = 0usize;
    let mut no_room = 0usize;
    for mut element in pack.elements {
        if session
            .prefs
            .saved_elements
            .iter()
            .any(|own| same_sticker(own, &element))
        {
            duplicates += 1;
            continue;
        }
        if session.prefs.saved_elements.len() >= MAX_SAVED_ELEMENTS {
            no_room += 1;
            continue;
        }
        if session
            .prefs
            .saved_elements
            .iter()
            .chain(SavedElement::built_ins().iter())
            .any(|own| own.id == element.id)
        {
            // A fresh id; the sanitizer makes it unique.
            element.id = String::new();
        }
        session.prefs.saved_elements.push(element);
        imported += 1;
    }
    session.prefs.sticker_folders.extend(pack.folders);
    let mut out = commit(session);
    out["imported"] = json!(imported);
    out["skippedDuplicates"] = json!(duplicates);
    out["skippedNoRoom"] = json!(no_room);
    out["sourceName"] = json!(pack.source_name);
    Ok(out)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreferenceSyncParams {
    appearance: Option<bool>,
    toolbar: Option<bool>,
}

/// Chooses which preferences this device takes from other devices. Not synced itself.
pub(crate) fn cmd_preference_sync(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: PreferenceSyncParams = parse_optional_params(id, params)?;
    if let Some(v) = p.appearance {
        session.prefs.sync_appearance = v;
    }
    if let Some(v) = p.toolbar {
        session.prefs.sync_toolbar = v;
    }
    let _ = session.save_prefs();
    session.bump_revision();
    Ok(json!({
        "appearance": session.prefs.sync_appearance,
        "toolbar": session.prefs.sync_toolbar,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use drawcraft_doc::StrokeSample;

    fn run(s: &mut Session, id: &str, params: Value) -> Result<Value, EngineError> {
        s.execute(id, &params)
    }

    /// A session with two saved stickers, `a` and `b`.
    fn session_with_stickers() -> (Session, String, String) {
        let mut s = Session::default();
        let mut ids = Vec::new();
        for (i, name) in ["Star", "Check"].iter().enumerate() {
            let x = 100.0 + 80.0 * i as f64;
            s.execute(
                "stroke.draw",
                &json!({ "kind": "BallPen", "points": [
                    StrokeSample::from_xy_pressure(x, 100.0, 0.7),
                    StrokeSample::from_xy_pressure(x + 30.0, 130.0, 0.7),
                ]}),
            )
            .unwrap();
            let stroke = s.doc.strokes.last().unwrap().id.0;
            let out = run(
                &mut s,
                "element.save",
                json!({ "name": name, "targets": [{ "kind": "stroke", "id": stroke }] }),
            )
            .unwrap();
            ids.push(out["element"]["id"].as_str().unwrap().to_string());
        }
        (s, ids[0].clone(), ids[1].clone())
    }

    #[test]
    fn folders_can_be_created_renamed_and_deleted() {
        let (mut s, a, b) = session_with_stickers();
        let out = run(
            &mut s,
            "element.folderCreate",
            json!({ "path": "School/Maths" }),
        )
        .unwrap();
        assert_eq!(out["folders"], json!(["School", "School/Maths"]));
        run(
            &mut s,
            "element.setFolder",
            json!({ "id": a, "folder": "school/maths" }),
        )
        .unwrap();
        assert_eq!(
            s.prefs.saved_elements[0].folder_path.as_deref(),
            Some("School/Maths"),
            "the existing spelling wins"
        );
        run(
            &mut s,
            "element.setFolder",
            json!({ "id": b, "folder": "School" }),
        )
        .unwrap();

        let out = run(
            &mut s,
            "element.folderRename",
            json!({ "from": "School", "to": "Uni" }),
        )
        .unwrap();
        assert_eq!(out["folders"], json!(["Uni", "Uni/Maths"]));
        assert_eq!(
            s.prefs.saved_elements[0].folder_path.as_deref(),
            Some("Uni/Maths")
        );
        assert!(
            run(
                &mut s,
                "element.folderRename",
                json!({ "from": "Uni", "to": "Uni/Deep" })
            )
            .is_err()
        );
        assert!(
            run(
                &mut s,
                "element.folderRename",
                json!({ "from": "Nope", "to": "X" })
            )
            .is_err()
        );

        let out = run(
            &mut s,
            "element.folderDelete",
            json!({ "path": "Uni/Maths" }),
        )
        .unwrap();
        assert_eq!(out["folders"], json!(["Uni"]));
        assert_eq!(
            s.prefs.saved_elements[0].folder_path.as_deref(),
            Some("Uni")
        );
        let out = run(
            &mut s,
            "element.folderDelete",
            json!({ "path": "Uni", "delete_stickers": true }),
        )
        .unwrap();
        assert_eq!(out["deletedStickers"], 2);
        assert!(s.prefs.saved_elements.is_empty());
        assert!(run(&mut s, "element.folderCreate", json!({ "path": " / " })).is_err());
    }

    #[test]
    fn folder_names_whose_case_changes_byte_length_rename_cleanly() {
        let (mut s, a, _) = session_with_stickers();
        // The Kelvin sign lowercases to an ASCII `k` (3 bytes to 1).
        run(
            &mut s,
            "element.folderCreate",
            json!({ "path": "\u{212A}elvin/Sub" }),
        )
        .unwrap();
        run(
            &mut s,
            "element.setFolder",
            json!({ "id": a, "folder": "kelvin/sub/" }),
        )
        .unwrap();
        assert_eq!(
            s.prefs.saved_elements[0].folder_path.as_deref(),
            Some("\u{212A}elvin/Sub")
        );
        run(
            &mut s,
            "element.folderRename",
            json!({ "from": "kelvin", "to": "Heat" }),
        )
        .unwrap();
        assert_eq!(s.prefs.sticker_folders, ["Heat", "Heat/Sub"]);
        assert_eq!(
            s.prefs.saved_elements[0].folder_path.as_deref(),
            Some("Heat/Sub")
        );
        assert!(is_in_folder(Some("Heat/Sub"), "heat"));
        assert!(!is_in_folder(Some("Heater"), "Heat"));
        assert!(!is_in_folder(Some("Heat"), "Heat/Sub"));
    }

    #[test]
    fn stickers_can_be_renamed_but_built_ins_cannot() {
        let (mut s, a, _) = session_with_stickers();
        let out = run(
            &mut s,
            "element.rename",
            json!({ "id": a, "name": "  Gold\u{7} star " }),
        )
        .unwrap();
        assert_eq!(out["name"], "Gold star");
        assert!(run(&mut s, "element.rename", json!({ "id": a, "name": "   " })).is_err());
        let built_in = SavedElement::built_ins()[0].id.clone();
        assert!(
            run(
                &mut s,
                "element.rename",
                json!({ "id": built_in, "name": "x" })
            )
            .is_err()
        );
        assert!(run(&mut s, "element.setFolder", json!({ "id": "missing" })).is_err());
    }

    #[test]
    fn packs_round_trip_between_sessions_without_duplicates() {
        let (mut s, a, _) = session_with_stickers();
        run(&mut s, "element.folderCreate", json!({ "path": "Empty" })).unwrap();
        run(
            &mut s,
            "element.setFolder",
            json!({ "id": a, "folder": "Shapes" }),
        )
        .unwrap();
        let out = run(
            &mut s,
            "element.exportPack",
            json!({ "in_memory": true, "source_name": "Desk" }),
        )
        .unwrap();
        assert_eq!(out["count"], 2);
        let b64 = out["base64_bytes"].as_str().unwrap().to_string();

        let mut other = Session::default();
        let out = run(
            &mut other,
            "element.importPack",
            json!({ "base64_bytes": b64 }),
        )
        .unwrap();
        assert_eq!(out["imported"], 2);
        assert_eq!(out["sourceName"], "Desk");
        assert_eq!(other.prefs.sticker_folders, ["Empty", "Shapes"]);
        assert_eq!(
            other.prefs.saved_elements[0].folder_path.as_deref(),
            Some("Shapes")
        );
        let again = run(
            &mut other,
            "element.importPack",
            json!({ "base64_bytes": b64 }),
        )
        .unwrap();
        assert_eq!(again["imported"], 0);
        assert_eq!(again["skippedDuplicates"], 2);

        // Only one folder, and a file on disk.
        let dir = std::env::temp_dir().join(format!("dc-stickers-{}", std::process::id()));
        let path = dir.join("shapes.dcraftstickers");
        let out = run(
            &mut s,
            "element.exportPack",
            json!({ "folder": "Shapes", "path": path.to_string_lossy() }),
        )
        .unwrap();
        assert_eq!(out["count"], 1);
        let mut third = Session::default();
        let out = run(
            &mut third,
            "element.importPack",
            json!({ "path": path.to_string_lossy() }),
        )
        .unwrap();
        assert_eq!(out["imported"], 1);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            run(
                &mut Session::default(),
                "element.exportPack",
                json!({ "in_memory": true })
            )
            .is_err()
        );
        assert!(
            run(
                &mut third,
                "element.importPack",
                json!({ "bytes": [1, 2, 3] })
            )
            .is_err()
        );
        assert!(run(&mut third, "element.importPack", json!({})).is_err());
    }

    #[test]
    fn import_stops_at_the_sticker_limit() {
        let (mut s, _, _) = session_with_stickers();
        let b64 = run(&mut s, "element.exportPack", json!({ "in_memory": true })).unwrap()["base64_bytes"]
            .as_str()
            .unwrap()
            .to_string();
        let mut full = Session::default();
        let template = s.prefs.saved_elements[0].clone();
        full.prefs.saved_elements = (0..MAX_SAVED_ELEMENTS)
            .map(|i| SavedElement {
                id: format!("el_fill_{i}"),
                name: format!("Fill {i}"),
                ..template.clone()
            })
            .collect();
        let out = run(
            &mut full,
            "element.importPack",
            json!({ "base64_bytes": b64 }),
        )
        .unwrap();
        assert_eq!(out["imported"], 0);
        assert_eq!(out["skippedNoRoom"], 2);
        assert_eq!(full.prefs.saved_elements.len(), MAX_SAVED_ELEMENTS);
    }

    #[test]
    fn preference_sync_keeps_this_devices_appearance_and_toolbar_when_turned_off() {
        let mut s = Session::default();
        let out = run(
            &mut s,
            "sync.setPreferenceSync",
            json!({ "appearance": false, "toolbar": false }),
        )
        .unwrap();
        assert_eq!(out, json!({ "appearance": false, "toolbar": false }));
        s.prefs.ui_scale = 1.25;
        s.prefs.pen_sizes[0] = 3.5;

        let mut remote = drawcraft_doc::UserStudioConfig {
            ui_scale: 0.8,
            scribble_to_erase: true,
            ..Default::default()
        };
        remote.pen_sizes[0] = 9.0;
        let adopted = s.prefs.adopt_remote(&remote);
        assert!((adopted.ui_scale - 1.25).abs() < 1e-6);
        assert!((adopted.pen_sizes[0] - 3.5).abs() < 1e-6);
        assert!(adopted.scribble_to_erase, "other preferences still arrive");
        assert!(!adopted.sync_appearance && !adopted.sync_toolbar);

        run(
            &mut s,
            "sync.setPreferenceSync",
            json!({ "appearance": true }),
        )
        .unwrap();
        let adopted = s.prefs.adopt_remote(&remote);
        assert!((adopted.ui_scale - 0.8).abs() < 1e-6);
        assert!(
            (adopted.pen_sizes[0] - 3.5).abs() < 1e-6,
            "toolbar sync is still off"
        );
        assert!(run(&mut s, "sync.setPreferenceSync", json!({ "theme": true })).is_err());
    }
}
