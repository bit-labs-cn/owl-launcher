use crate::models::{FrontendTarget, OwlApp, SiteInfo, WorkspaceConfig};
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 读文件前的大小上限：只读清单与配置，超限说明不是我们关心的文件。
const MAX_TEXT_BYTES: u64 = 512 * 1024;

/// 判定一个目录是不是独立前端工程：这些框架配置存在，才有可启动的 dev server。
const SITE_CONFIG_FILES: [&str; 6] = [
    "nuxt.config.ts",
    "nuxt.config.js",
    "nuxt.config.mjs",
    "vite.config.ts",
    "vite.config.js",
    "astro.config.mjs",
];

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "owl-launcher" | "node_modules" | "dev" | "target" | "dist" | "build" | "vendor"
        )
}

/// 扫描根目录下的 owl 应用（支持根目录本身就是应用，以及 1~2 层子目录）。
///
/// 判定只看两件事：`go.mod` 依赖 `bit-labs.cn/owl`，`main.go` 调 `owl.NewApp`。
/// 目录里没有这两个文件就不当成 owl 应用，避免把前端包、脚本目录混进来。
pub fn scan_root(root: &Path, suffix: &str) -> Vec<OwlApp> {
    let mut apps = Vec::new();

    if let Some(root_name) = root.file_name().and_then(|value| value.to_str()) {
        if let Some(mut app) = scan_app(root, root, root_name, suffix) {
            app.rel_dir = ".".to_string();
            apps.push(app);
            return apps;
        }
    }

    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return apps,
    };

    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();

    for dir in dirs {
        let name = match dir.file_name().and_then(|value| value.to_str()) {
            Some(value) => value.to_string(),
            None => continue,
        };
        if should_skip_dir(&name) {
            continue;
        }
        if let Some(app) = scan_app(root, &dir, &name, suffix) {
            apps.push(app);
            continue;
        }
        if is_workspace_root(&dir) {
            continue;
        }
        if let Ok(sub_entries) = fs::read_dir(&dir) {
            let mut sub_dirs: Vec<PathBuf> = sub_entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            sub_dirs.sort();
            for sub_dir in sub_dirs {
                let Some(sub_name) = sub_dir.file_name().and_then(|value| value.to_str()) else {
                    continue;
                };
                if should_skip_dir(sub_name) {
                    continue;
                }
                let nested_id = format!("{name}/{sub_name}");
                if let Some(app) = scan_app(root, &sub_dir, &nested_id, suffix) {
                    apps.push(app);
                }
            }
        }
    }

    apps
}

/// 把配置里的域名覆盖应用到扫描结果上。启动、展示、写网关都用应用过覆盖的副本。
pub fn apply_overrides(
    apps: &[OwlApp],
    ws: &WorkspaceConfig,
    expose_api_domain: bool,
) -> Vec<OwlApp> {
    let mut result = apps.to_vec();
    for app in &mut result {
        if !expose_api_domain {
            app.backend_domain = String::new();
        }
        let backend_key = format!("{}::backend", app.id);
        if let Some(domain) = ws.domains.get(&backend_key) {
            app.backend_domain = domain.clone();
        }
        for front in &mut app.fronts {
            let key = format!("{}::front::{}", app.id, front.key);
            if let Some(domain) = ws.domains.get(&key) {
                front.domain = domain.clone();
            }
        }
    }
    result
}

fn scan_app(root: &Path, dir: &Path, name: &str, suffix: &str) -> Option<OwlApp> {
    let go_mod = read_text(&dir.join("go.mod"))?;
    if !go_mod.contains("bit-labs.cn/owl") {
        return None;
    }
    let main_go = read_text(&dir.join("main.go"))?;
    if !main_go.contains("owl.NewApp") {
        return None;
    }

    let app_conf = read_text(&dir.join("conf/app.yaml")).unwrap_or_default();
    let app_name = parse_scalar(&app_conf, "app-name").unwrap_or_else(|| name.to_string());

    let router_conf = read_text(&dir.join("conf/router.yaml")).unwrap_or_default();
    let mut warnings = Vec::new();
    let backend_port = match parse_router_port(&router_conf) {
        Some(port) => Some(port),
        None => {
            warnings.push("conf/router.yaml 里没有 server.port，先启动一次生成配置后再扫描".to_string());
            None
        }
    };

    // 先收集前端，再确定域名前缀：前缀优先取管理端声明的 VITE_APP_SYSTEM。
    let mut fronts = collect_frontends(dir);
    let base = domain_base(&app_name, name, &fronts);
    for front in &mut fronts {
        front.domain = default_frontend_domain(&base, &front.key, suffix);
    }

    let title = fronts
        .iter()
        .find(|front| front.key == "admin" && !front.title.is_empty())
        .map(|front| front.title.clone())
        .unwrap_or_else(|| app_name.clone());

    for front in &mut fronts {
        if front.key != "admin" && front.title.is_empty() {
            front.title = format!("{title} {}", front.role);
        }
    }

    // 后端域名默认 `<base>-api`，方便直接调接口；可在设置里关掉。
    let backend_domain = format!("{base}-api{suffix}");

    Some(OwlApp {
        id: name.to_string(),
        name: app_name,
        title,
        dir: dir.to_string_lossy().into_owned(),
        rel_dir: relative_to(root, dir),
        has_backend: true,
        backend_port,
        backend_domain,
        fronts,
        warnings,
    })
}

fn collect_frontends(app_dir: &Path) -> Vec<FrontendTarget> {
    let frontend_dir = app_dir.join("frontend");
    let mut candidates: Vec<PathBuf> = Vec::new();

    if frontend_dir.join("package.json").is_file() {
        candidates.push(frontend_dir.clone());
    }
    if let Ok(entries) = fs::read_dir(&frontend_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("package.json").is_file())
            .collect();
        dirs.sort();
        candidates.extend(dirs);
    }

    let mut fronts = Vec::new();
    for dir in candidates {
        let package = read_text(&dir.join("package.json")).unwrap_or_default();
        // 没有 dev 脚本的前端包在这里起不来，直接跳过。
        if !package.contains("\"dev\"") {
            continue;
        }

        let sub = dir
            .strip_prefix(&frontend_dir)
            .ok()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let key = if sub.is_empty() {
            "root".to_string()
        } else {
            sub.replace('/', "-")
        };

        let env = read_frontend_env(&dir);
        let port_hint = env
            .get("VITE_PORT")
            .and_then(|value| value.trim().parse::<u16>().ok())
            .unwrap_or(5173);
        let system = env
            .get("VITE_APP_SYSTEM")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| key.clone());
        let title = env
            .get("VITE_APP_TITLE")
            .map(|value| value.trim().to_string())
            .unwrap_or_default();

        fronts.push(FrontendTarget {
            role: role_label(&key),
            rel_dir: relative_to(app_dir, &dir),
            system,
            title,
            port_hint,
            domain: String::new(),
            key,
            dir: dir.to_string_lossy().into_owned(),
            external: false,
        });
    }

    fronts
}

/// 扫描根目录下独立的用户端站点。
///
/// owl 应用自己的 `frontend/*` 由 `collect_frontends` 处理；这里只看应用目录之外：
/// 单体仓库的 `apps/*`、`frontend/*`、`packages/*`，以及直接放在根目录下的前端工程。
pub fn discover_sites(root: &Path, apps: &[OwlApp]) -> Vec<SiteInfo> {
    let app_dirs: Vec<PathBuf> = apps.iter().map(|app| PathBuf::from(&app.dir)).collect();
    let mut sites: Vec<SiteInfo> = Vec::new();

    if !app_dirs.iter().any(|app| app == root) {
        if let Some(mut site) = read_site(root, root) {
            if site.id.is_empty() {
                site.id = site.name.clone();
                site.rel_dir = ".".to_string();
            }
            sites.push(site);
        }
    }

    let Ok(entries) = fs::read_dir(root) else {
        return sites;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();

    for dir in dirs {
        let Some(name) = dir.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "owl-launcher" || name == "dev" || name == "node_modules" {
            continue;
        }
        // owl 应用目录里的前端已经作为该应用的前端入口收集过，不重复算站点。
        if app_dirs.iter().any(|app| app == &dir) {
            continue;
        }

        if is_workspace_root(&dir) {
            for group in ["apps", "frontend", "packages"] {
                let Ok(entries) = fs::read_dir(dir.join(group)) else {
                    continue;
                };
                let mut subs: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect();
                subs.sort();
                for sub in subs {
                    if let Some(site) = read_site(root, &sub) {
                        sites.push(site);
                    }
                }
            }
        }

        if let Some(site) = read_site(root, &dir) {
            sites.push(site);
        }
    }

    sites.sort_by(|a, b| a.id.cmp(&b.id));
    sites.dedup_by(|a, b| a.id == b.id);
    sites
}

/// 把站点关联到应用：显式配置优先，其次按站点代理/`.env` 指向的后端端口匹配。
pub fn resolve_links(
    sites: &[SiteInfo],
    apps: &[OwlApp],
    ws: &WorkspaceConfig,
) -> HashMap<String, Option<String>> {
    let mut links = HashMap::new();
    for site in sites {
        if let Some(raw) = ws.site_links.get(&site.id) {
            let chosen = raw.trim();
            let app_id = if chosen.is_empty() {
                None
            } else {
                apps.iter().find(|app| app.id == chosen).map(|app| app.id.clone())
            };
            links.insert(site.id.clone(), app_id);
            continue;
        }

        let matched = apps
            .iter()
            .find(|app| {
                app.backend_port
                    .map(|port| site.api_ports.contains(&port))
                    .unwrap_or(false)
            })
            .map(|app| app.id.clone());
        links.insert(site.id.clone(), matched);
    }
    links
}

/// 把关联到应用的站点挂进 `fronts`，之后启动、停止、网关、日志都按前端入口走。
pub fn attach_sites(
    apps: &mut [OwlApp],
    sites: &[SiteInfo],
    ws: &WorkspaceConfig,
    domain_suffix: &str,
) {
    let links = resolve_links(sites, apps, ws);

    for app in apps.iter_mut() {
        for site in sites {
            let attached = links
                .get(&site.id)
                .and_then(|value| value.as_deref())
                .map(|value| value == app.id)
                .unwrap_or(false);
            if !attached {
                continue;
            }

            let key = format!("site-{}", site_key(&site.name));
            if app.fronts.iter().any(|front| front.key == key) {
                continue;
            }

            let override_key = format!("{}::front::{}", app.id, key);
            let domain = ws
                .domains
                .get(&override_key)
                .cloned()
                .unwrap_or_else(|| {
                    format!("{}{}", slugify(&site.name), domain_suffix)
                });

            app.fronts.push(FrontendTarget {
                key,
                role: "用户端".to_string(),
                dir: site.dir.clone(),
                rel_dir: site.rel_dir.clone(),
                title: site.title.clone(),
                system: site_key(&site.name),
                port_hint: site.port.unwrap_or(0),
                domain,
                external: true,
            });
        }
    }
}

fn is_workspace_root(dir: &Path) -> bool {
    if dir.join("pnpm-workspace.yaml").is_file() {
        return true;
    }
    read_text(&dir.join("package.json"))
        .map(|text| text.contains("\"workspaces\""))
        .unwrap_or(false)
}

/// 读一个目录的前端清单。没有 dev 脚本或没有框架配置的目录不是站点。
fn read_site(root: &Path, dir: &Path) -> Option<SiteInfo> {
    let package = read_text(&dir.join("package.json"))?;
    let dev = parse_dev_script(&package)?;
    // `pnpm -r dev` 这类聚合脚本会把仓库里所有站点一起拉起来，不能当成单个站点。
    if dev.contains(" -r ") || dev.contains("--recursive") {
        return None;
    }

    let config = SITE_CONFIG_FILES
        .iter()
        .find_map(|file| read_text(&dir.join(file)))?;

    let name = dir.file_name()?.to_str()?.to_string();
    let title = parse_title(&config).unwrap_or_else(|| name.clone());
    let port = parse_dev_port(&dev).or_else(|| parse_dev_server_port(&config));

    let mut api_ports = collect_api_ports(&config);
    for file in [".env", ".env.local", ".env.development", ".env.example"] {
        if let Some(text) = read_text(&dir.join(file)) {
            api_ports.extend(collect_api_ports(&text));
        }
    }
    api_ports.sort_unstable();
    api_ports.dedup();

    let rel = relative_to(root, dir);
    Some(SiteInfo {
        id: rel.clone(),
        title,
        dir: dir.to_string_lossy().into_owned(),
        rel_dir: rel,
        port,
        api_ports,
        attached_app: None,
        linked_manually: false,
        name,
    })
}

/// `scripts.dev` 的字符串内容；只认最简单的 `"dev": "..."`。
fn parse_dev_script(package: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""dev"\s*:\s*"([^"]*)""#).unwrap());
    let caps = re.captures(package)?;
    Some(caps.get(1)?.as_str().to_string())
}

/// dev 脚本里显式写的端口：`--port 3100` / `--port=3100` / `-p 3001`。
fn parse_dev_port(dev: &str) -> Option<u16> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?:--port[= ]|-p\s+)(\d{2,5})").unwrap());
    let caps = re.captures(dev)?;
    caps.get(1)?.as_str().parse::<u16>().ok()
}

/// 框架配置里声明的端口：devServer / nitro / server 块优先，兜底取第一个 `port:`。
fn parse_dev_server_port(config: &str) -> Option<u16> {
    for block in ["devServer", "nitro", "server"] {
        if let Some(port) = parse_block_port(config, block) {
            return Some(port);
        }
    }
    parse_block_port(config, "")
}

/// 只在指定顶层块（按缩进判断范围）里找 `port:`；块名为空时取全文第一个。
fn parse_block_port(text: &str, block: &str) -> Option<u16> {
    let mut in_block = false;
    let mut base_indent = 0usize;

    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();

        if !block.is_empty() {
            if !in_block {
                if trimmed.starts_with(&format!("{block}:")) {
                    in_block = true;
                    base_indent = indent;
                    // `nitro: { port: 3000 }` 这种一行写完的块，直接从头行里取。
                    if let Some(port) = port_in_fragment(trimmed) {
                        return Some(port);
                    }
                }
                continue;
            }
            if indent <= base_indent && !trimmed.starts_with('}') {
                in_block = false;
                continue;
            }
        }

        let Some(rest) = trimmed.strip_prefix("port:") else {
            continue;
        };
        let value = rest
            .trim()
            .trim_end_matches(',')
            .trim_matches(|ch| ch == '\'' || ch == '"');
        if let Ok(port) = value.parse::<u16>() {
            return Some(port);
        }
    }
    None
}

/// 从一段文本里取第一个 `port: <数字>`。
fn port_in_fragment(text: &str) -> Option<u16> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"port:\s*(\d{2,5})").unwrap());
    let caps = re.captures(text)?;
    caps.get(1)?.as_str().parse::<u16>().ok()
}

/// 页面标题：`title: '...'`，只用于展示。
fn parse_title(config: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"title:\s*['"]([^'"]+)['"]"#).unwrap());
    let caps = re.captures(config)?;
    let title = caps.get(1)?.as_str().trim();
    if title.is_empty() {
        None
    } else {
        Some(title.to_string())
    }
}

/// 站点代理或 API 环境变量指向的本机端口，用来和后端 `server.port` 对上。
///
/// 只认 `api` / `proxy` / `target` / `backend` 这类键，避免把站点自己的 SSO 跳转地址
/// （例如 `ssoOrigin = localhost:3001`）误当成后端。
fn collect_api_ports(text: &str) -> Vec<u16> {
    static KEY_RE: OnceLock<Regex> = OnceLock::new();
    static PORT_RE: OnceLock<Regex> = OnceLock::new();
    let key_re = KEY_RE.get_or_init(|| {
        Regex::new(r"(?i)(api[_a-z]*origin|api[_a-z]*base|api[_a-z]*url|nuxt_api|vite_api|proxy|target|routeRules|backend)")
            .unwrap()
    });
    let port_re = PORT_RE.get_or_init(|| {
        Regex::new(r"(?:127\.0\.0\.1|localhost|0\.0\.0\.0):(\d{2,5})").unwrap()
    });

    let mut ports = Vec::new();
    for line in text.lines() {
        if !key_re.is_match(line) {
            continue;
        }
        for caps in port_re.captures_iter(line) {
            if let Some(port) = caps.get(1).and_then(|value| value.as_str().parse::<u16>().ok()) {
                ports.push(port);
            }
        }
    }
    ports
}

/// 目录名去掉 `-site` / `-web` / `-app` 后缀，作为前端入口的稳定 key。
fn site_key(name: &str) -> String {
    let base = name
        .strip_suffix("-site")
        .or_else(|| name.strip_suffix("-web"))
        .or_else(|| name.strip_suffix("-app"))
        .unwrap_or(name);
    slugify(base)
}

fn read_frontend_env(dir: &Path) -> HashMap<String, String> {    let mut env = HashMap::new();
    for file in [".env", ".env.local", ".env.development"] {
        if let Some(text) = read_text(&dir.join(file)) {
            env.extend(parse_env(&text));
        }
    }
    env
}

fn role_label(key: &str) -> String {
    match key {
        "admin" => "管理端".to_string(),
        "web" => "前台".to_string(),
        "app" => "移动端".to_string(),
        "site" => "站点".to_string(),
        "root" => "前端".to_string(),
        other => format!("{other} 前端"),
    }
}

fn domain_base(app_name: &str, dir_name: &str, fronts: &[FrontendTarget]) -> String {
    let from_admin = fronts
        .iter()
        .find(|front| front.key == "admin")
        .map(|front| front.system.clone())
        .filter(|value| !value.is_empty() && value != "admin");
    let raw = from_admin
        .or_else(|| {
            let trimmed = dir_name.trim_start_matches("owl-").to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        })
        .unwrap_or_else(|| app_name.to_string());
    slugify(&raw)
}

fn default_frontend_domain(base: &str, front_key: &str, suffix: &str) -> String {
    if front_key == "admin" || front_key == "root" {
        format!("{base}{suffix}")
    } else {
        format!("{base}-{front_key}{suffix}")
    }
}

/// 域名前缀统一成小写字母、数字与连字符，避免拼出非法域名。
pub fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed
    }
}

/// 规范化后缀：接受 `bitlabs.test` / `.bitlabs.test` / `.dev.bit-labs.cn`，统一成带前导点的小写形式。
///
/// 后缀只决定域名尾部，必须能安全写进 Caddy 与 hosts，所以标签规则与域名一致。
pub fn normalize_suffix(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    let body = trimmed.trim_start_matches('.');
    if body.is_empty() || body.len() > 100 {
        return None;
    }
    let valid = body.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    });
    if valid {
        Some(format!(".{body}"))
    } else {
        None
    }
}

/// 校验域名：只允许 `[a-z0-9-.]`、必须落在给定后缀之下，防止把任意文本写进 Caddy/hosts。
pub fn is_safe_domain(domain: &str, suffix: &str) -> bool {
    let trimmed = domain.trim();
    if trimmed.len() > 120 || !trimmed.ends_with(suffix) {
        return false;
    }
    let body = &trimmed[..trimmed.len() - suffix.len()];
    if body.is_empty() {
        return false;
    }
    body.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    })
}

fn read_text(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_TEXT_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// `KEY = value` 形式，允许两侧空白与包裹引号。
pub fn parse_env(text: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_start_matches("export ").trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim().trim_matches(|ch| ch == '"' || ch == '\'');
        result.insert(key.to_string(), value.to_string());
    }
    result
}

/// 只解析顶级标量，够读 `app-name` 这类一行一个键的配置。
fn parse_scalar(text: &str, key: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix(&format!("{key}:")) else {
            continue;
        };
        let value = rest.trim().trim_matches(|ch| ch == '"' || ch == '\'');
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// 读 `router.yaml` 的 `server.port`：只在 `server:` 这个顶层块的子层级找 `port`。
pub fn parse_router_port(text: &str) -> Option<u16> {
    let mut in_server = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        if indent == 0 {
            in_server = trimmed.starts_with("server:");
            continue;
        }
        if !in_server {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("port:") else {
            continue;
        };
        // 行尾注释不算值：`port: 8008  # 监听端口` 也要能读出来。
        let value = rest
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        if let Ok(port) = value.parse::<u16>() {
            return Some(port);
        }
    }
    None
}

fn relative_to(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(|value| value.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"))
}

/// 顶层 `server:` 块所在的行号。缩进 0 的键才算顶层，避免命中其它块里的同名键。
fn find_server_block(lines: &[String]) -> Option<usize> {
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.len() == trimmed.len() && trimmed.starts_with("server:") {
            return Some(index);
        }
    }
    None
}

/// 把 `server.port` 改成 `port`，保留其余内容与行尾注释。
///
/// 文件里没有 `server:` 块时只补一个最小块；其余键由框架启动时按模板补齐。
pub fn apply_server_port(text: &str, port: u16) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut lines: Vec<String> = normalized.lines().map(|line| line.to_string()).collect();

    let Some(start) = find_server_block(&lines) else {
        let mut out = normalized.trim_end_matches('\n').to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("server:\n  host: \"0.0.0.0\"\n");
        out.push_str(&format!("  port: {port}\n"));
        return out;
    };

    // 块边界：缩进回到 0 的第一行（含顶层注释）就结束；块内只看 port / host。
    let mut port_line = None;
    let mut host_line = None;
    for index in (start + 1)..lines.len() {
        let line = &lines[index];
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        if line.len() == trimmed.len() {
            break;
        }
        if trimmed.starts_with("port:") {
            port_line = Some(index);
        } else if trimmed.starts_with("host:") {
            host_line = Some(index);
        }
    }

    if let Some(index) = port_line {
        let line = lines[index].clone();
        // 只换 `port:` 后面的值，行尾注释和它前面的空白原样保留。
        let (head, comment) = match line.find('#') {
            Some(pos) => (line[..pos].to_string(), line[pos..].to_string()),
            None => (line.clone(), String::new()),
        };
        let key_end = head.find("port:").unwrap_or(0) + "port:".len();
        let value = &head[key_end..];
        let padding = &value[value.trim_end().len()..];
        lines[index] = format!("{} {port}{padding}{comment}", &head[..key_end]);
    } else {
        let (insert_at, indent) = match host_line {
            Some(index) => {
                let line = &lines[index];
                let indent = line[..line.len() - line.trim_start().len()].to_string();
                (index + 1, indent)
            }
            None => (start + 1, "  ".to_string()),
        };
        lines.insert(insert_at, format!("{indent}port: {port}"));
    }

    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// 把端口写回 `conf/router.yaml`；文件不存在时创建只含 server 块的最小配置。
pub fn write_server_port(app_dir: &Path, port: u16) -> Result<(), String> {
    let conf = app_dir.join("conf");
    fs::create_dir_all(&conf).map_err(|err| format!("创建 conf 目录失败：{err}"))?;
    let path = conf.join("router.yaml");
    let text = read_text(&path).unwrap_or_default();
    fs::write(&path, apply_server_port(&text, port))
        .map_err(|err| format!("写入 {} 失败：{err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_server_port_only_under_server_block() {
        let text = r#"
mode: debug
server:
  host: "0.0.0.0"
  port: 8003
  tls:
    enabled: false
metrics:
  enabled: false
  port: 9999
"#;
        assert_eq!(parse_router_port(text), Some(8003));
    }

    #[test]
    fn parses_env_with_quotes_and_spaces() {
        let env = parse_env(
            r#"
# comment
VITE_APP_SYSTEM = quality
VITE_APP_TITLE = "项目质量管理"
VITE_PORT=8851
"#,
        );
        assert_eq!(env.get("VITE_APP_SYSTEM").unwrap(), "quality");
        assert_eq!(env.get("VITE_APP_TITLE").unwrap(), "项目质量管理");
        assert_eq!(env.get("VITE_PORT").unwrap(), "8851");
    }

    #[test]
    fn slugify_keeps_domain_safe() {
        assert_eq!(slugify("owl-quality_manage"), "owl-quality-manage");
        assert_eq!(slugify("质量管理"), "app");
    }

    #[test]
    fn domain_must_end_with_suffix() {
        assert!(is_safe_domain("quality.bitlabs.test", ".bitlabs.test"));
        assert!(is_safe_domain("quality-api.bitlabs.test", ".bitlabs.test"));
        assert!(!is_safe_domain("quality.example.com", ".bitlabs.test"));
        assert!(!is_safe_domain("..bitlabs.test", ".bitlabs.test"));
        // 换后缀后旧域名不再合法，新后缀下的域名可以。
        assert!(!is_safe_domain("quality.bitlabs.test", ".dev.bit-labs.cn"));
        assert!(is_safe_domain("quality.dev.bit-labs.cn", ".dev.bit-labs.cn"));
    }

    #[test]
    fn defaults_admin_to_base_domain() {
        assert_eq!(
            default_frontend_domain("quality", "admin", ".bitlabs.test"),
            "quality.bitlabs.test"
        );
        assert_eq!(
            default_frontend_domain("quality", "web", ".bitlabs.test"),
            "quality-web.bitlabs.test"
        );
        assert_eq!(
            default_frontend_domain("quality", "web", ".dev.bit-labs.cn"),
            "quality-web.dev.bit-labs.cn"
        );
    }

    #[test]
    fn scans_only_owl_apps_and_reads_ports() {
        // 放在 target 下：仓库可写、随构建产物一起被忽略，不依赖 %TEMP% 的权限。
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("scan-test")
            .join(std::process::id().to_string());
        fs::remove_dir_all(&root).ok();
        let app = root.join("demo-shop");
        fs::create_dir_all(app.join("conf")).unwrap();
        fs::create_dir_all(app.join("frontend/admin")).unwrap();
        fs::write(
            app.join("go.mod"),
            "module demo\n\nrequire bit-labs.cn/owl v1.2.3\n",
        )
        .unwrap();
        fs::write(
            app.join("main.go"),
            "package main\nfunc main() { owl.NewApp(&Demo{}).WebShell() }\n",
        )
        .unwrap();
        fs::write(
            app.join("conf/router.yaml"),
            "mode: debug\nserver:\n  host: 0.0.0.0\n  port: 9001\n",
        )
        .unwrap();
        fs::write(app.join("conf/app.yaml"), "app-name: \"demo\"\n").unwrap();
        fs::write(
            app.join("frontend/admin/package.json"),
            "{\"scripts\":{\"dev\":\"vite\"}}",
        )
        .unwrap();
        fs::write(
            app.join("frontend/admin/.env"),
            "VITE_APP_SYSTEM = demo\nVITE_APP_TITLE = 演示系统\nVITE_PORT=8870\n",
        )
        .unwrap();

        let plain = root.join("plain-tool");
        fs::create_dir_all(&plain).unwrap();
        fs::write(plain.join("go.mod"), "module plain\n").unwrap();
        fs::write(plain.join("main.go"), "package main\nfunc main() {}\n").unwrap();

        let apps = scan_root(&root, &crate::models::default_suffix());
        assert_eq!(apps.len(), 1, "非 owl 目录必须被跳过");
        let demo = &apps[0];
        assert_eq!(demo.id, "demo-shop");
        assert_eq!(demo.name, "demo");
        assert_eq!(demo.title, "演示系统");
        assert_eq!(demo.backend_port, Some(9001));
        assert_eq!(demo.fronts.len(), 1);
        assert_eq!(demo.fronts[0].key, "admin");
        assert_eq!(demo.fronts[0].domain, "demo.bitlabs.test");
        assert_eq!(demo.backend_domain, "demo-api.bitlabs.test");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn discovers_standalone_sites_and_links_by_api_port() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("site-test")
            .join(std::process::id().to_string());
        fs::remove_dir_all(&root).ok();

        let app = root.join("owl-forum");
        fs::create_dir_all(app.join("conf")).unwrap();
        fs::create_dir_all(app.join("frontend/admin")).unwrap();
        fs::write(app.join("go.mod"), "module forum\n\nrequire bit-labs.cn/owl v1.2.3\n").unwrap();
        fs::write(app.join("main.go"), "package main\nfunc main() { owl.NewApp(&Forum{}) }\n").unwrap();
        fs::write(app.join("conf/router.yaml"), "server:\n  port: 8001\n").unwrap();
        fs::write(app.join("conf/app.yaml"), "app-name: \"forum\"\n").unwrap();
        fs::write(app.join("frontend/admin/package.json"), "{\"scripts\":{\"dev\":\"vite\"}}").unwrap();
        fs::write(app.join("frontend/admin/.env"), "VITE_APP_SYSTEM = forum\n").unwrap();

        let repo = root.join("bit-labs-frontend");
        fs::create_dir_all(repo.join("apps/forum-site")).unwrap();
        fs::write(repo.join("pnpm-workspace.yaml"), "packages:\n  - 'apps/*'\n").unwrap();

        let forum_site = repo.join("apps/forum-site");
        fs::write(
            forum_site.join("package.json"),
            "{\"name\":\"bitlabs-web\",\"scripts\":{\"dev\":\"nuxt dev\"}}",
        )
        .unwrap();
        fs::write(
            forum_site.join("nuxt.config.ts"),
            "export default defineNuxtConfig({\n  app: { head: { title: 'BitLabs 论坛' } },\n  routeRules: { '/api/**': { proxy: 'http://127.0.0.1:8001/api/**' } },\n  nitro: { port: 3000 },\n})\n",
        )
        .unwrap();

        let sso_site = repo.join("apps/sso-site");
        fs::create_dir_all(&sso_site).unwrap();
        fs::write(
            sso_site.join("package.json"),
            "{\"scripts\":{\"dev\":\"nuxt dev --port 3101\"}}",
        )
        .unwrap();
        fs::write(
            sso_site.join("nuxt.config.ts"),
            "const apiOrigin = (process.env.NUXT_API_ORIGIN || 'http://127.0.0.1:9999')\nconst ssoOrigin = 'http://localhost:3101'\nexport default defineNuxtConfig({ devServer: { port: 3101 } })\n",
        )
        .unwrap();

        let apps = scan_root(&root, &crate::models::default_suffix());
        assert_eq!(apps.len(), 1);
        let sites = discover_sites(&root, &apps);
        assert_eq!(sites.len(), 2, "两个独立站点都要发现");

        let forum = sites.iter().find(|site| site.name == "forum-site").unwrap();
        assert_eq!(forum.port, Some(3000));
        assert_eq!(forum.api_ports, vec![8001]);
        assert_eq!(forum.title, "BitLabs 论坛");

        let sso = sites.iter().find(|site| site.name == "sso-site").unwrap();
        assert_eq!(sso.port, Some(3101), "dev 脚本里的端口优先于配置");
        assert_eq!(sso.api_ports, vec![9999], "ssoOrigin 不能当成后端端口");

        let config = WorkspaceConfig::default();
        let suffix = crate::models::default_suffix();
        let mut decorated = apply_overrides(&apps, &config, true);
        attach_sites(&mut decorated, &sites, &config, &suffix);
        let forum_app = &decorated[0];
        let attached: Vec<&FrontendTarget> = forum_app.fronts.iter().filter(|front| front.external).collect();
        assert_eq!(attached.len(), 1, "只有论坛站点按 8001 自动关联");
        assert_eq!(attached[0].key, "site-forum");
        assert_eq!(attached[0].role, "用户端");
        assert_eq!(attached[0].domain, "forum-site.bitlabs.test");
        assert_eq!(attached[0].port_hint, 3000);

        // 手动把 sso-site 挂到论坛上；再显式“不跟随”后必须消失。
        let mut manual = config.clone();
        manual.site_links.insert("bit-labs-frontend/apps/sso-site".to_string(), "owl-forum".to_string());
        let mut linked = apply_overrides(&apps, &manual, true);
        attach_sites(&mut linked, &sites, &manual, &suffix);
        assert_eq!(linked[0].fronts.iter().filter(|front| front.external).count(), 2);

        let mut detached = config.clone();
        detached.site_links.insert("bit-labs-frontend/apps/forum-site".to_string(), String::new());
        let mut off = apply_overrides(&apps, &detached, true);
        attach_sites(&mut off, &sites, &detached, &suffix);
        assert!(off[0].fronts.iter().all(|front| !front.external), "显式不跟随要生效");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rewrites_only_the_port_inside_server_block() {
        let text = "mode: debug\n# 服务器配置\nserver:\n  # 监听地址\n  host: \"0.0.0.0\"\n  # 监听端口\n  port: 8008  # 旧端口\n  read-timeout: 60\n# 指标\nmetrics:\n  port: 9999\n";
        let updated = apply_server_port(text, 8016);
        assert!(updated.contains("  port: 8016  # 旧端口"));
        assert!(updated.contains("metrics:\n  port: 9999"), "其它块的 port 不能动");
        assert!(updated.contains("  host: \"0.0.0.0\""));
        assert_eq!(parse_router_port(&updated), Some(8016));
        assert!(updated.ends_with('\n'));
    }

    #[test]
    fn inserts_port_after_host_when_missing() {
        let text = "server:\n  host: \"0.0.0.0\"\n  read-timeout: 60\n";
        let updated = apply_server_port(text, 8020);
        let lines: Vec<&str> = updated.lines().collect();
        assert_eq!(lines[0], "server:");
        assert_eq!(lines[1], "  host: \"0.0.0.0\"");
        assert_eq!(lines[2], "  port: 8020");
        assert_eq!(parse_router_port(&updated), Some(8020));
    }

    #[test]
    fn creates_server_block_when_file_is_empty_or_missing_it() {
        assert_eq!(
            apply_server_port("", 8030),
            "server:\n  host: \"0.0.0.0\"\n  port: 8030\n"
        );
        let partial = apply_server_port("mode: debug\n", 8031);
        assert!(partial.starts_with("mode: debug\n\nserver:"));
        assert_eq!(parse_router_port(&partial), Some(8031));
    }

    #[test]
    fn writes_port_to_disk_and_rescan_picks_it_up() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("port-test")
            .join(std::process::id().to_string());
        fs::remove_dir_all(&root).ok();
        let app = root.join("owl-demo");
        fs::create_dir_all(app.join("conf")).unwrap();
        fs::write(app.join("go.mod"), "module demo\n\nrequire bit-labs.cn/owl v1.2.3\n").unwrap();
        fs::write(app.join("main.go"), "package main\nfunc main() { owl.NewApp(&Demo{}) }\n").unwrap();
        fs::write(app.join("conf/app.yaml"), "app-name: \"demo\"\n").unwrap();
        let router = "# 路由配置\nmode: debug\nserver:\n  host: \"0.0.0.0\"\n  # 监听端口\n  port: 9001\n  read-timeout: 60\n";
        fs::write(app.join("conf/router.yaml"), router).unwrap();

        write_server_port(&app, 9012).unwrap();

        let text = fs::read_to_string(app.join("conf/router.yaml")).unwrap();
        assert!(text.contains("  port: 9012"));
        assert!(text.contains("# 监听端口"), "注释要保留");
        assert!(text.contains("read-timeout: 60"), "其它键要保留");

        let apps = scan_root(&root, &crate::models::default_suffix());
        assert_eq!(apps[0].backend_port, Some(9012));

        // 没有 conf 目录的应用也能落一个最小配置，重启后由框架补齐其它键。
        let bare = root.join("owl-bare");
        fs::create_dir_all(&bare).unwrap();
        fs::write(bare.join("go.mod"), "module bare\n\nrequire bit-labs.cn/owl v1.2.3\n").unwrap();
        fs::write(bare.join("main.go"), "package main\nfunc main() { owl.NewApp(&Bare{}) }\n").unwrap();
        write_server_port(&bare, 9020).unwrap();
        let apps = scan_root(&root, &crate::models::default_suffix());
        let scanned = apps.iter().find(|app| app.id == "owl-bare").unwrap();
        assert_eq!(scanned.backend_port, Some(9020));
        assert!(scanned.warnings.is_empty(), "补齐端口后不应再报缺少 server.port");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn normalizes_suffix_and_rejects_bad_input() {
        assert_eq!(normalize_suffix("bitlabs.test").as_deref(), Some(".bitlabs.test"));
        assert_eq!(normalize_suffix(" .BitLabs.Test. ").as_deref(), Some(".bitlabs.test"));
        assert_eq!(normalize_suffix(".dev.bit-labs.cn").as_deref(), Some(".dev.bit-labs.cn"));
        assert_eq!(normalize_suffix("").as_deref(), None);
        assert_eq!(normalize_suffix(".").as_deref(), None);
        assert_eq!(normalize_suffix("a..b").as_deref(), None);
        assert_eq!(normalize_suffix("bad suffix").as_deref(), None);
        assert_eq!(normalize_suffix("-lead.cn").as_deref(), None);
    }

    /// 手动探针：OWL_LAUNCHER_SCAN_ROOT=d:\project\bit-labs cargo test probe_real_workspace -- --nocapture
    #[test]
    fn probe_real_workspace() {
        let Ok(root) = std::env::var("OWL_LAUNCHER_SCAN_ROOT") else {
            return;
        };
        let apps = scan_root(Path::new(&root), &crate::models::default_suffix());
        for app in &apps {
            println!(
                "{} | title={} | backend={:?} | fronts={}",
                app.id,
                app.title,
                app.backend_port,
                app.fronts
                    .iter()
                    .map(|front| format!("{}={}={}", front.key, front.role, front.domain))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let sites = discover_sites(Path::new(&root), &apps);
        for site in &sites {
            println!(
                "site {} | port={:?} | api={:?} | title={}",
                site.rel_dir, site.port, site.api_ports, site.title
            );
        }
        assert!(!apps.is_empty(), "工作区里应该至少识别出一个 owl 应用");
    }
}
