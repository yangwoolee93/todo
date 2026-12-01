use std::thread;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter};

use crate::document::{self, document_path, read_document, write_document};
use crate::google::{self, StoredAuth};
use crate::transfer::{self, MergeSummary};

const FOLDER_NAME: &str = "Arc";
const FILE_NAME: &str = "arc.json";
const PREVIOUS_NAME: &str = "arc.previous.json";
const README_NAME: &str = "README.md";
const README: &str = "\
# Arc

이 폴더는 Arc 앱이 만든 동기화 폴더입니다.
메모와 할 일을 이 Google 계정 드라이브에 맞춰 두기 위해 사용합니다.

- arc.json : 현재 동기화 데이터
- arc.previous.json : 직전 동기화본 (1개만 유지합니다)
- README.md : 이 안내 파일

이 폴더나 안의 파일을 지우거나 이름을 바꾸면 동기화가 끊기거나 데이터가 맞지 않을 수 있습니다.
앱에서 로그아웃해도 이 폴더는 그대로 남습니다.
";
const HOUR_MS: i64 = 3_600_000;
const MIME: &str = "application/json";

#[derive(Debug, Clone, Serialize)]
pub struct GoogleSyncReport {
    pub added: u64,
    pub updated: u64,
    pub deleted: u64,
    pub unchanged: bool,
    pub changed: bool,
    pub saved: bool,
    pub last_run_at: i64,
}

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        google::SYNC_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn start(app: AppHandle) {
    thread::Builder::new()
        .name("arc-drive-backup".into())
        .spawn(move || {
            thread::sleep(Duration::from_secs(2));
            loop {
                if due(&app) {
                    if let Ok(Some(report)) = run(&app) {
                        let _ = app.emit("google-backup", &report);
                    }
                }
                thread::sleep(Duration::from_secs(60));
            }
        })
        .ok();
}

#[tauri::command]
pub async fn google_sync(app: AppHandle) -> Result<GoogleSyncReport, String> {
    let worker = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || run(&worker))
        .await
        .map_err(|err| err.to_string())?;
    match result {
        Ok(Some(report)) => {
            let _ = app.emit("google-backup", &report);
            Ok(report)
        }
        Ok(None) => Err("저장할 내용이 없습니다.".into()),
        Err(err) => Err(err),
    }
}

fn due(app: &AppHandle) -> bool {
    if google::LOGIN_BUSY.load(std::sync::atomic::Ordering::SeqCst)
        || google::SYNC_BUSY.load(std::sync::atomic::Ordering::SeqCst)
    {
        return false;
    }
    let stored = google::read_auth(app);
    let connected = stored.refresh_token.is_some() || stored.access_token.is_some();
    if !connected || !stored.drive_granted {
        return false;
    }
    match stored.last_run_at {
        Some(at) => google::now_ms().saturating_sub(at) >= HOUR_MS,
        None => true,
    }
}

fn run(app: &AppHandle) -> Result<Option<GoogleSyncReport>, String> {
    if google::LOGIN_BUSY.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("로그인을 진행 중입니다.".into());
    }
    if google::SYNC_BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err("동기화 중입니다.".into());
    }
    let _busy = Busy;
    google::emit_status(app);
    let result = sync_inner(app);
    drop(_busy);
    google::emit_status(app);
    result
}

fn sync_inner(app: &AppHandle) -> Result<Option<GoogleSyncReport>, String> {
    let mut stored = google::read_auth(app);
    let connected = stored.refresh_token.is_some() || stored.access_token.is_some();
    if !connected {
        return Err("Google 계정을 연결해 주세요.".into());
    }
    if !stored.drive_granted {
        return Err("Drive 권한을 허용해 주세요.".into());
    }
    let token = google::access_token(app, &mut stored)?;
    stored = google::read_auth(app);

    let folder = match ensure_folder(&token, stored.drive_folder_id.as_deref()) {
        Ok(id) => id,
        Err(err) => return deny(app, &mut stored, err),
    };
    stored.drive_folder_id = Some(folder.clone());
    if let Err(err) = ensure_readme(&token, &folder) {
        return deny(app, &mut stored, err);
    }

    let file_id = match resolve(&token, &folder, stored.drive_file_id.as_deref(), FILE_NAME) {
        Ok(id) => id,
        Err(err) => return deny(app, &mut stored, err),
    };
    stored.drive_file_id = file_id.clone();

    let remote_raw = if let Some(id) = file_id.as_deref() {
        match download(&token, id) {
            Ok(raw) => Some(raw),
            Err(err) => return deny(app, &mut stored, err),
        }
    } else {
        None
    };

    let path = document_path(app)?;
    let applied = document::with_document(|| {
        let local = read_document(&path)?;
        let has_local = local.get("menu").is_some_and(Value::is_object);
        if !has_local && remote_raw.is_none() {
            return Ok(None);
        }
        Ok(Some(apply_merge(&path, local, remote_raw.as_deref())?))
    })?;

    let Some(applied) = applied else {
        google::write_auth(app, &stored)?;
        return Ok(None);
    };

    if applied.saved {
        if let Some(raw) = remote_raw.as_deref() {
            let previous = match upsert(
                &token,
                &folder,
                stored.drive_previous_id.as_deref(),
                PREVIOUS_NAME,
                raw,
            ) {
                Ok(id) => id,
                Err(err) => return deny(app, &mut stored, err),
            };
            stored.drive_previous_id = Some(previous);
        }
        let saved_id = match upsert(
            &token,
            &folder,
            stored.drive_file_id.as_deref(),
            FILE_NAME,
            &applied.body,
        ) {
            Ok(id) => id,
            Err(err) => return deny(app, &mut stored, err),
        };
        stored.drive_file_id = Some(saved_id);
    }

    let last_run_at = google::now_ms();
    stored.last_run_at = Some(last_run_at);
    stored.last_added = applied.added;
    stored.last_updated = applied.updated;
    stored.last_deleted = applied.deleted;
    stored.last_unchanged = applied.unchanged;
    stored.last_saved = applied.saved;
    google::write_auth(app, &stored)?;

    Ok(Some(GoogleSyncReport {
        added: applied.added,
        updated: applied.updated,
        deleted: applied.deleted,
        unchanged: applied.unchanged,
        changed: applied.changed,
        saved: applied.saved,
        last_run_at,
    }))
}

struct Applied {
    added: u64,
    updated: u64,
    deleted: u64,
    unchanged: bool,
    changed: bool,
    saved: bool,
    body: String,
}

fn apply_merge(
    path: &std::path::Path,
    local: Map<String, Value>,
    remote_raw: Option<&str>,
) -> Result<Applied, String> {
    let remote = match remote_raw {
        Some(raw) => Some(parse_backup(raw)?),
        None => None,
    };
    let (merged, summary) = match remote.as_ref() {
        Some(remote) => transfer::merge_documents(&local, remote),
        None => (local.clone(), MergeSummary::default()),
    };
    let changed = merged != local;
    if changed {
        write_document(path, &merged)?;
    }
    let saved = match remote.as_ref() {
        Some(remote) if same_content(&merged, remote) && !has_device_fields(remote) => false,
        _ => true,
    };
    let added = summary.added as u64;
    let updated = summary.updated as u64;
    let deleted = summary.deleted as u64;
    let unchanged = !changed && !saved && added + updated + deleted == 0;
    Ok(Applied {
        added,
        updated,
        deleted,
        unchanged,
        changed,
        saved,
        body: pretty_content(&merged),
    })
}

fn deny(
    app: &AppHandle,
    stored: &mut StoredAuth,
    err: String,
) -> Result<Option<GoogleSyncReport>, String> {
    if err.contains("드라이브 권한이 없습니다") {
        stored.drive_granted = false;
        google::write_auth(app, stored)?;
    }
    Err(err)
}

fn parse_backup(raw: &str) -> Result<Map<String, Value>, String> {
    let mut value: Value = serde_json::from_str(raw)
        .map_err(|_| "Drive의 JSON을 읽지 못했습니다.".to_string())?;
    let Some(doc) = value.as_object_mut() else {
        return Err("Drive의 JSON을 읽지 못했습니다.".into());
    };
    if let Some(menu) = doc.get_mut("menu").and_then(Value::as_object_mut) {
        if !menu.get("selection").is_some_and(Value::is_object) {
            menu.insert(
                "selection".to_string(),
                serde_json::json!({ "pageId": null, "groupId": null }),
            );
        }
    }
    let raw = serde_json::to_string(&value).map_err(|err| err.to_string())?;
    transfer::parse_import(&raw).map_err(|_| "Drive의 JSON을 읽지 못했습니다.".to_string())
}

fn same_content(left: &Map<String, Value>, right: &Map<String, Value>) -> bool {
    content_value(left) == content_value(right)
}

fn has_device_fields(doc: &Map<String, Value>) -> bool {
    let menu = doc.get("menu").and_then(Value::as_object);
    if menu.is_some_and(|menu| menu.contains_key("selection")) {
        return true;
    }
    if menu
        .and_then(|menu| menu.get("groups"))
        .and_then(Value::as_array)
        .is_some_and(|groups| {
            groups.iter().any(|group| {
                group
                    .as_object()
                    .is_some_and(|group| group.contains_key("collapsed"))
            })
        })
    {
        return true;
    }
    doc.get("timelineViews")
        .and_then(Value::as_array)
        .is_some_and(|views| {
            views.iter().any(|view| {
                view.as_object()
                    .is_some_and(|view| view.contains_key("active"))
            })
        })
}

fn content_value(doc: &Map<String, Value>) -> Value {
    Value::Object(strip_device(doc))
}

fn pretty_content(doc: &Map<String, Value>) -> String {
    let json = serde_json::to_string_pretty(&content_value(doc)).unwrap_or_else(|_| "{}".into());
    format!("{json}\n")
}

fn strip_device(doc: &Map<String, Value>) -> Map<String, Value> {
    let mut copy = doc.clone();
    if let Some(menu) = copy.get_mut("menu").and_then(Value::as_object_mut) {
        menu.remove("selection");
        if let Some(groups) = menu.get_mut("groups").and_then(Value::as_array_mut) {
            for group in groups {
                if let Some(obj) = group.as_object_mut() {
                    obj.remove("collapsed");
                }
            }
        }
    }
    if let Some(views) = copy.get_mut("timelineViews").and_then(Value::as_array_mut) {
        for view in views {
            if let Some(obj) = view.as_object_mut() {
                obj.remove("active");
            }
        }
    }
    copy
}

fn ensure_folder(token: &str, known_id: Option<&str>) -> Result<String, String> {
    if let Some(id) = alive_id(token, known_id)? {
        return Ok(id);
    }
    let query = format!(
        "mimeType = 'application/vnd.google-apps.folder' and name = '{}' and trashed = false and appProperties has {{ key='arc' and value='1' }}",
        escape_query(FOLDER_NAME)
    );
    if let Some(id) = find_file(token, &query)? {
        return Ok(id);
    }
    let res = google::http()?
        .post("https://www.googleapis.com/drive/v3/files")
        .bearer_auth(token)
        .json(&serde_json::json!({
            "name": FOLDER_NAME,
            "mimeType": "application/vnd.google-apps.folder",
            "description": "Arc 앱 동기화 폴더입니다. 지우지 마세요.",
            "appProperties": { "arc": "1" }
        }))
        .send()
        .map_err(|err| format!("드라이브 폴더를 만들지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    let file: DriveFile = res
        .json()
        .map_err(|_| "드라이브 폴더 정보를 읽지 못했습니다.".to_string())?;
    file.id
        .ok_or_else(|| "드라이브 폴더 ID를 받지 못했습니다.".into())
}

fn resolve(
    token: &str,
    folder_id: &str,
    known_id: Option<&str>,
    name: &str,
) -> Result<Option<String>, String> {
    if let Some(id) = alive_id(token, known_id)? {
        move_into_folder(token, &id, folder_id)?;
        return Ok(Some(id));
    }
    let query = format!(
        "name = '{}' and '{folder_id}' in parents and trashed = false and appProperties has {{ key='arc' and value='1' }}",
        escape_query(name)
    );
    Ok(find_file(token, &query)?)
}

fn ensure_readme(token: &str, folder_id: &str) -> Result<(), String> {
    let query = format!(
        "name = '{}' and '{}' in parents and trashed = false",
        escape_query(README_NAME),
        escape_query(folder_id)
    );
    if find_file(token, &query)?.is_some() {
        return Ok(());
    }
    create(token, folder_id, README_NAME, "text/markdown", README)?;
    Ok(())
}

fn upsert(
    token: &str,
    folder_id: &str,
    known_id: Option<&str>,
    name: &str,
    body: &str,
) -> Result<String, String> {
    if let Some(id) = resolve(token, folder_id, known_id, name)? {
        upload(token, &id, body)?;
        return Ok(id);
    }
    create(token, folder_id, name, MIME, body)
}

fn download(token: &str, file_id: &str) -> Result<String, String> {
    let res = google::http()?
        .get(format!("https://www.googleapis.com/drive/v3/files/{file_id}"))
        .query(&[("alt", "media")])
        .bearer_auth(token)
        .send()
        .map_err(|err| format!("드라이브 파일을 받지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    res.text()
        .map_err(|_| "드라이브 파일을 읽지 못했습니다.".to_string())
}

fn create(token: &str, folder_id: &str, name: &str, mime: &str, body: &str) -> Result<String, String> {
    let boundary = format!("arc_backup_{}", google::now_ms());
    let metadata = serde_json::json!({
        "name": name,
        "mimeType": mime,
        "parents": [folder_id],
        "appProperties": { "arc": "1" }
    });
    let payload = format!(
        "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: {mime}\r\n\r\n{body}\r\n--{boundary}--\r\n"
    );
    let res = google::http()?
        .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart")
        .bearer_auth(token)
        .header(
            "Content-Type",
            format!("multipart/related; boundary={boundary}"),
        )
        .body(payload)
        .send()
        .map_err(|err| format!("드라이브에 올리지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    let file: DriveFile = res
        .json()
        .map_err(|_| "드라이브 파일 정보를 읽지 못했습니다.".to_string())?;
    file.id
        .ok_or_else(|| "드라이브 파일 ID를 받지 못했습니다.".into())
}

fn upload(token: &str, file_id: &str, body: &str) -> Result<(), String> {
    let res = google::http()?
        .patch(format!(
            "https://www.googleapis.com/upload/drive/v3/files/{file_id}?uploadType=media"
        ))
        .bearer_auth(token)
        .header("Content-Type", MIME)
        .body(body.to_string())
        .send()
        .map_err(|err| format!("드라이브에 올리지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    Ok(())
}

fn alive_id(token: &str, id: Option<&str>) -> Result<Option<String>, String> {
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let res = google::http()?
        .get(format!("https://www.googleapis.com/drive/v3/files/{id}"))
        .bearer_auth(token)
        .query(&[("fields", "id,trashed")])
        .send()
        .map_err(|err| format!("드라이브 파일을 확인하지 못했습니다. ({err})"))?;
    if res.status().as_u16() == 404 {
        return Ok(None);
    }
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    let file: DriveFile = res
        .json()
        .map_err(|_| "드라이브 파일 정보를 읽지 못했습니다.".to_string())?;
    if file.trashed == Some(true) {
        return Ok(None);
    }
    Ok(file.id)
}

fn find_file(token: &str, query: &str) -> Result<Option<String>, String> {
    let res = google::http()?
        .get("https://www.googleapis.com/drive/v3/files")
        .bearer_auth(token)
        .query(&[
            ("q", query),
            ("fields", "files(id)"),
            ("pageSize", "1"),
            ("spaces", "drive"),
        ])
        .send()
        .map_err(|err| format!("드라이브에서 파일을 찾지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    let list: DriveFileList = res
        .json()
        .map_err(|_| "드라이브 목록을 읽지 못했습니다.".to_string())?;
    Ok(list.files.into_iter().flatten().find_map(|file| file.id))
}

fn move_into_folder(token: &str, file_id: &str, folder_id: &str) -> Result<(), String> {
    let res = google::http()?
        .get(format!("https://www.googleapis.com/drive/v3/files/{file_id}"))
        .bearer_auth(token)
        .query(&[("fields", "id,parents")])
        .send()
        .map_err(|err| format!("드라이브 파일을 확인하지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    let file: DriveFile = res
        .json()
        .map_err(|_| "드라이브 파일 정보를 읽지 못했습니다.".to_string())?;
    let parents = file.parents.unwrap_or_default();
    if parents.iter().any(|parent| parent == folder_id) {
        return Ok(());
    }
    let mut query = vec![("addParents", folder_id.to_string())];
    if !parents.is_empty() {
        query.push(("removeParents", parents.join(",")));
    }
    let res = google::http()?
        .patch(format!("https://www.googleapis.com/drive/v3/files/{file_id}"))
        .bearer_auth(token)
        .query(&query)
        .send()
        .map_err(|err| format!("드라이브 파일을 옮기지 못했습니다. ({err})"))?;
    if !res.status().is_success() {
        return Err(drive_error(res));
    }
    Ok(())
}

fn escape_query(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn drive_error(res: reqwest::blocking::Response) -> String {
    let status = res.status();
    let body = res.text().unwrap_or_default();
    if status.as_u16() == 401 {
        return "로그인이 만료되었습니다. 다시 로그인해 주세요.".into();
    }
    if status.as_u16() == 403
        && (body.contains("insufficient")
            || body.contains("ACCESS_TOKEN_SCOPE")
            || body.contains("insufficientPermissions"))
    {
        return "드라이브 권한이 없습니다. 로그아웃 후 다시 로그인해 주세요.".into();
    }
    format!("드라이브 요청에 실패했습니다. ({status})")
}

#[derive(Debug, serde::Deserialize)]
struct DriveFileList {
    files: Option<Vec<DriveFile>>,
}

#[derive(Debug, serde::Deserialize)]
struct DriveFile {
    id: Option<String>,
    #[serde(default)]
    trashed: Option<bool>,
    #[serde(default)]
    parents: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Map<String, Value> {
        json!({
            "version": 1,
            "lastImportedAt": 10,
            "lastExportedAt": 20,
            "menu": {
                "selection": { "pageId": "p1", "groupId": "g1" },
                "groups": [{ "id": "g1", "name": "일", "collapsed": true, "updatedAt": 5 }],
                "pages": [{
                    "id": "p1",
                    "groupId": "g1",
                    "name": "메모",
                    "type": "memo",
                    "updatedAt": 5
                }]
            },
            "memos": [{
                "id": "m1",
                "pageId": "p1",
                "title": "본문",
                "body": "",
                "tags": [],
                "pinned": false,
                "pinnedAt": null,
                "createdAt": 5,
                "updatedAt": 5,
                "deletedAt": null
            }],
            "todos": [],
            "todoStatuses": [],
            "timelineViews": [{
                "id": "v1",
                "pageId": "p1",
                "name": "기본",
                "join": "and",
                "sorts": [],
                "filters": [],
                "bars": [],
                "active": true,
                "updatedAt": 5
            }]
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn backup_body_drops_device_fields_and_keeps_import_time() {
        let doc = sample();
        let body: Value = serde_json::from_str(&pretty_content(&doc)).unwrap();
        assert!(body.get("menu").unwrap().get("selection").is_none());
        assert!(body["menu"]["groups"][0].get("collapsed").is_none());
        assert!(body["timelineViews"][0].get("active").is_none());
        assert_eq!(body["lastImportedAt"], 10);
        assert_eq!(body["memos"][0]["title"], "본문");
    }

    #[test]
    fn merge_keeps_local_import_time_and_device_fields() {
        let local = sample();
        let mut remote = sample();
        remote.insert("lastImportedAt".to_string(), json!(99));
        remote["memos"][0]["title"] = json!("원격");
        remote["memos"][0]["updatedAt"] = json!(9);
        let (merged, summary) = transfer::merge_documents(&local, &remote);
        assert_eq!(summary.updated, 1);
        assert_eq!(merged["lastImportedAt"], 10);
        assert_eq!(merged["menu"]["selection"]["pageId"], "p1");
        assert_eq!(merged["menu"]["groups"][0]["collapsed"], true);
        assert_eq!(merged["timelineViews"][0]["active"], true);
        assert_eq!(merged["memos"][0]["title"], "원격");
    }

    #[test]
    fn apply_writes_merged_items_without_import_stamp() {
        let dir = std::env::temp_dir().join(format!("arc-backup-{}", google::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("arc.json");
        let local = sample();
        let mut remote = sample();
        remote["memos"][0]["title"] = json!("원격");
        remote["memos"][0]["updatedAt"] = json!(9);
        remote.insert("lastImportedAt".to_string(), json!(99));
        let raw = serde_json::to_string(&Value::Object(strip_device(&remote))).unwrap();
        let applied = apply_merge(&path, local, Some(&raw)).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(applied.changed);
        assert_eq!(applied.updated, 1);
        assert_eq!(saved["lastImportedAt"], 10);
        assert_eq!(saved["memos"][0]["title"], "원격");
        assert_eq!(saved["menu"]["selection"]["pageId"], "p1");
        assert_eq!(saved["menu"]["groups"][0]["collapsed"], true);
        assert!(!dir.join("backups").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_without_selection_can_be_read() {
        let mut doc = sample();
        let stripped = strip_device(&doc);
        doc = stripped;
        let raw = serde_json::to_string(&Value::Object(doc)).unwrap();
        let parsed = parse_backup(&raw).unwrap();
        assert!(parsed["menu"].get("selection").is_some());
        assert_eq!(parsed["memos"][0]["id"], "m1");
    }
}
