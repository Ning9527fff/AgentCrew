use ai_gent_lib::relay_server::{build_router, RelayStore};
use ai_gent_lib::trae::{
    handle_mcp_request_for_target, resolve_bridge_credentials, McpBridgeTarget,
};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

/// Default bind address keeps the relay local unless `--bind` explicitly exposes it.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";

/// Default SQLite file path for standalone relay persistence.
const DEFAULT_DB_PATH: &str = "agentcrew-relay.sqlite";

enum CliMode {
    Relay { bind: String, db: PathBuf },
    TraeMcpStdio { target: McpBridgeTarget },
}

fn parse_args() -> Result<CliMode, String> {
    let mut bind = DEFAULT_BIND_ADDR.to_owned();
    let mut db = PathBuf::from(DEFAULT_DB_PATH);
    let mut trae_mcp = false;
    let mut runtime_file: Option<PathBuf> = None;
    let mut endpoint: Option<String> = None;
    let mut token: Option<String> = None;
    let mut iter = std::env::args().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--trae-mcp-stdio" => trae_mcp = true,
            "--runtime-file" => {
                let raw_path = iter
                    .next()
                    .ok_or_else(|| "参数 --runtime-file 缺少运行文件路径。".to_owned())?;
                runtime_file = Some(PathBuf::from(raw_path));
            }
            "--endpoint" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "参数 --endpoint 缺少本地桥接地址。".to_owned())?;
                endpoint = Some(value);
            }
            "--token" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "参数 --token 缺少本地桥接令牌。".to_owned())?;
                token = Some(value);
            }
            "--bind" => {
                bind = iter.next().ok_or_else(|| {
                    "参数 --bind 缺少监听地址（例如 127.0.0.1:8787）。".to_owned()
                })?;
            }
            "--db" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "参数 --db 缺少数据库文件路径。".to_owned())?;
                db = PathBuf::from(value);
            }
            "-h" | "--help" => {
                println!(
                    "用法:\n  agentcrew-relay [--bind <host:port>] [--db <path>]\n  agentcrew-relay --trae-mcp-stdio --runtime-file <path>\n  agentcrew-relay --trae-mcp-stdio --endpoint <url> --token <token>"
                );
                std::process::exit(0);
            }
            other => return Err(format!("不支持的命令行参数：{other}。")),
        }
    }

    if trae_mcp {
        if runtime_file.is_some() && (endpoint.is_some() || token.is_some()) {
            return Err("参数 --runtime-file 不能与 --endpoint 或 --token 同时使用。".into());
        }

        let target = if let Some(file_path) = runtime_file {
            if file_path.as_os_str().is_empty() {
                return Err("参数 --runtime-file 不能为空路径。".into());
            }
            McpBridgeTarget::RuntimeFile(file_path)
        } else if let (Some(raw_endpoint), Some(raw_token)) = (endpoint, token) {
            McpBridgeTarget::Static {
                endpoint: raw_endpoint,
                token: raw_token,
            }
        } else {
            return Err(
                "Trae MCP 桥接模式需要提供 --runtime-file，或同时提供 --endpoint 与 --token。"
                    .into(),
            );
        };

        return Ok(CliMode::TraeMcpStdio { target });
    }

    Ok(CliMode::Relay { bind, db })
}

async fn run_trae_mcp_stdio(target: McpBridgeTarget) -> Result<(), String> {
    match &target {
        McpBridgeTarget::Static { .. } => {
            resolve_bridge_credentials(&target)?;
        }
        McpBridgeTarget::RuntimeFile(path) if path.exists() => {
            resolve_bridge_credentials(&target)?;
        }
        McpBridgeTarget::RuntimeFile(_) => {}
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("初始化桥接客户端失败：{e}"))?;

    let runtime_handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();

        for line_result in stdin.lock().lines() {
            let raw_line = line_result.map_err(|e| format!("读取 MCP 标准输入失败：{e}"))?;
            if raw_line.trim().is_empty() {
                continue;
            }

            let response = match serde_json::from_str::<Value>(&raw_line) {
                Ok(request) => runtime_handle
                    .block_on(handle_mcp_request_for_target(&client, &request, &target)),
                Err(_) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {
                        "code": -32700,
                        "message": "无效的 JSON-RPC 请求。",
                    },
                })),
            };

            if let Some(payload) = response {
                writeln!(stdout, "{payload}").map_err(|e| format!("写入 MCP 标准输出失败：{e}"))?;
                stdout
                    .flush()
                    .map_err(|e| format!("刷新 MCP 标准输出失败：{e}"))?;
            }
        }

        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("agentcrew-relay 启动失败：{error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    match parse_args()? {
        CliMode::TraeMcpStdio { target } => run_trae_mcp_stdio(target).await,
        CliMode::Relay { bind, db } => {
            let store = RelayStore::open(&db)?;
            let listener = tokio::net::TcpListener::bind(&bind)
                .await
                .map_err(|e| format!("无法绑定监听地址 {bind}：{e}"))?;
            let local_addr = listener
                .local_addr()
                .map_err(|e| format!("无法读取监听地址：{e}"))?;
            println!("agentcrew-relay 已启动，监听 http://{local_addr}");
            axum::serve(listener, build_router(store))
                .await
                .map_err(|e| format!("Relay HTTP 服务异常退出：{e}"))
        }
    }
}

#[cfg(test)]
pub(crate) use ai_gent_lib::{relay_protocol, relay_server};

#[cfg(test)]
#[path = "../relay_server/tests.rs"]
mod relay_server_tests;
