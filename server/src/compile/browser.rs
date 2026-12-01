use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU8, Ordering};

use axum::{extract::State, http::StatusCode, Json};
use axum_extra::extract::cookie::SignedCookieJar;
use base64::prelude::{Engine as _, BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use typst::syntax::package::PackageSpec;
use typst_kit::downloader::SystemDownloader;
use typst_kit::packages::SystemPackages;

use crate::admin::site_settings::{load_settings, save_settings};
use crate::admin::users::require_admin;
use crate::compile::compiler::ProjectInput;
use crate::compile::handlers::{resolve_source, CompileRequest};
use crate::AppState;

const MODE_KEY: &str = "browser_compile.mode";
const MAX_PACKAGE_FILES: usize = 2_000;
const MAX_PACKAGE_BYTES: usize = 100 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 200 * 1024 * 1024;

static MODE: AtomicU8 = AtomicU8::new(0);
type ApiError = (StatusCode, String);

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum CompileMode {
    Browser,
    Server,
}

impl CompileMode {
    fn value(self) -> u8 {
        match self {
            Self::Browser => 1,
            Self::Server => 2,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct BrowserCompilePolicy {
    pub mode: CompileMode,
}

#[derive(Serialize)]
pub struct BrowserInput {
    entrypoint: String,
    files: HashMap<String, String>,
    packages: HashMap<String, HashMap<String, String>>,
    editable_paths: Vec<String>,
    today: (i32, u32, u32),
    now: i64,
}

fn current_mode() -> CompileMode {
    match MODE.load(Ordering::Relaxed) {
        2 => CompileMode::Server,
        _ => CompileMode::Browser,
    }
}

pub fn mode() -> CompileMode {
    current_mode()
}

pub async fn reload(state: &AppState) {
    let settings = load_settings(state, "browser_compile.").await;
    let mode = if settings
        .get(MODE_KEY)
        .is_some_and(|value| value == "server")
    {
        CompileMode::Server
    } else {
        CompileMode::Browser
    };
    MODE.store(mode.value(), Ordering::Relaxed);
}

pub async fn own_policy() -> Json<BrowserCompilePolicy> {
    Json(BrowserCompilePolicy {
        mode: current_mode(),
    })
}

pub async fn get_policy(
    State(state): State<AppState>,
    jar: SignedCookieJar,
) -> Result<Json<BrowserCompilePolicy>, ApiError> {
    require_admin(&state, &jar).await?;
    reload(&state).await;
    Ok(Json(BrowserCompilePolicy {
        mode: current_mode(),
    }))
}

pub async fn update_policy(
    State(state): State<AppState>,
    jar: SignedCookieJar,
    client: crate::accounts::client_info::ClientInfo,
    Json(policy): Json<BrowserCompilePolicy>,
) -> Result<Json<BrowserCompilePolicy>, ApiError> {
    let admin_id = require_admin(&state, &jar).await?;
    let value = match policy.mode {
        CompileMode::Browser => "browser",
        CompileMode::Server => "server",
    };
    save_settings(&state, &[(MODE_KEY, value.to_string())])
        .await
        .map_err(crate::server_errors::hidden)?;
    reload(&state).await;
    crate::admin::audit::record(
        &state,
        &admin_id,
        &client,
        "settings.browser_compile",
        "",
        value,
    )
    .await;
    Ok(Json(policy))
}

fn package_specs(files: &HashMap<String, Vec<u8>>) -> Vec<PackageSpec> {
    let mut found = HashSet::new();
    for source in files
        .iter()
        .filter(|(path, _)| path.ends_with(".typ"))
        .filter_map(|(_, data)| std::str::from_utf8(data).ok())
    {
        for (start, _) in source.match_indices("@preview/") {
            let tail = &source[start..];
            let end = tail
                .find(|c: char| {
                    !(c.is_ascii_alphanumeric() || matches!(c, '@' | '/' | '-' | '_' | '.' | ':'))
                })
                .unwrap_or(tail.len());
            if let Ok(spec) = tail[..end].parse::<PackageSpec>() {
                found.insert(spec);
            }
        }
    }
    found.into_iter().collect()
}

fn safe_path(path: &Path) -> Option<String> {
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some(path.to_string_lossy().replace('\\', "/"))
}

fn collect_package(root: &Path) -> Result<HashMap<String, Vec<u8>>, String> {
    fn visit(
        root: &Path,
        directory: &Path,
        files: &mut HashMap<String, Vec<u8>>,
        total: &mut usize,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(directory).map_err(|error| error.to_string())?;
        for entry in entries.filter_map(Result::ok) {
            let file_type = entry.file_type().map_err(|error| error.to_string())?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                visit(root, &entry.path(), files, total)?;
            } else if file_type.is_file() {
                let relative = entry
                    .path()
                    .strip_prefix(root)
                    .ok()
                    .and_then(safe_path)
                    .ok_or("Package has an invalid path")?;
                let data = std::fs::read(entry.path()).map_err(|error| error.to_string())?;
                *total = total.saturating_add(data.len());
                if files.len() >= MAX_PACKAGE_FILES || *total > MAX_PACKAGE_BYTES {
                    return Err("Package is too large".into());
                }
                files.insert(relative, data);
            }
        }
        Ok(())
    }
    let mut files = HashMap::new();
    let mut total = 0;
    visit(root, root, &mut files, &mut total)?;
    Ok(files)
}

fn attach_universe_packages(input: &mut ProjectInput) -> Result<(), String> {
    let packages = SystemPackages::new(SystemDownloader::new("TypstDrive browser compiler"));
    let mut loaded = HashSet::new();
    loop {
        let pending: Vec<_> = package_specs(&input.files)
            .into_iter()
            .chain(input.packages.values().flat_map(package_specs))
            .filter(|spec| !loaded.contains(spec))
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        if loaded.len() + pending.len() > 50 {
            return Err("Document imports too many packages".into());
        }
        for spec in pending {
            let root = packages
                .obtain(&spec)
                .map_err(|error| format!("Could not load {spec}: {error}"))?;
            let files = collect_package(root.path())?;
            loaded.insert(spec.clone());
            input
                .packages
                .insert(format!("@preview/{}:{}", spec.name, spec.version), files);
        }
    }
}

fn remote_urls(input: &ProjectInput) -> HashSet<String> {
    let mut urls = HashSet::new();
    for source in input
        .files
        .values()
        .chain(input.packages.values().flat_map(|files| files.values()))
        .filter_map(|data| std::str::from_utf8(data).ok())
    {
        for literal in source.split('"').skip(1).step_by(2) {
            if (literal.starts_with("https://") || literal.starts_with("http://"))
                && !literal.chars().any(char::is_whitespace)
            {
                urls.insert(literal.to_string());
            }
        }
    }
    urls
}

fn attach_remote_files(input: &mut ProjectInput) -> Result<(), String> {
    let budget = crate::compile::remote_files::RemoteBudget::default();
    for url in remote_urls(input) {
        let path = url.replacen("://", ":/", 1);
        let bytes = crate::compile::remote_files::fetch_for_browser(&url, &budget)
            .map_err(|error| error.to_string())?;
        input.files.insert(path, bytes.to_vec());
    }
    Ok(())
}

fn encoded(input: ProjectInput, editable_paths: Vec<String>) -> Result<BrowserInput, String> {
    let total = input
        .files
        .values()
        .chain(input.packages.values().flat_map(|files| files.values()))
        .map(Vec::len)
        .sum::<usize>();
    if total > MAX_TOTAL_BYTES {
        return Err("Compile input is larger than 200 MB".into());
    }
    let encode = |files: HashMap<String, Vec<u8>>| {
        files
            .into_iter()
            .map(|(path, data)| (path, BASE64_STANDARD.encode(data)))
            .collect()
    };
    let now = chrono::Local::now();
    Ok(BrowserInput {
        entrypoint: input.entrypoint,
        files: encode(input.files),
        packages: input
            .packages
            .into_iter()
            .map(|(name, files)| (name, encode(files)))
            .collect(),
        editable_paths,
        today: (chrono::Datelike::year(&now), chrono::Datelike::month(&now), chrono::Datelike::day(&now)),
        now: now.timestamp(),
    })
}

pub async fn input_handler(
    State(state): State<AppState>,
    jar: SignedCookieJar,
    Json(payload): Json<CompileRequest>,
) -> Result<Json<BrowserInput>, ApiError> {
    if current_mode() == CompileMode::Server {
        return Err((
            StatusCode::CONFLICT,
            "Browser compilation is disabled".into(),
        ));
    }
    let user_id = jar
        .get("session_user_id")
        .map(|cookie| cookie.value().to_string());
    let mut editable_paths: Vec<String> = payload
        .files
        .as_ref()
        .map(|files| files.keys().cloned().collect())
        .unwrap_or_else(|| vec!["main.typ".into()]);
    let source = resolve_source(&state, &payload, &user_id)
        .await
        .ok_or((StatusCode::UNAUTHORIZED, "Unauthorized".into()))?;
    if payload.project_id.is_some() && !editable_paths.contains(&source.input.entrypoint) {
        editable_paths.push(source.input.entrypoint.clone());
    }
    if crate::compile::render::is_latex(&source.input) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "LaTeX uses server compilation".into(),
        ));
    }
    let mut input = source.input;
    for (index, data) in crate::compile::fonts::shared_fonts().browser_fonts().into_iter().enumerate() {
        input.files.insert(format!("__typstdrive_system_font_{index}.ttf"), data);
    }
    tokio::task::spawn_blocking(move || {
        attach_universe_packages(&mut input)?;
        attach_remote_files(&mut input)?;
        encoded(input, editable_paths)
    })
    .await
    .map_err(crate::server_errors::hidden)?
    .map(Json)
    .map_err(|message| (StatusCode::BAD_GATEWAY, message))
}
