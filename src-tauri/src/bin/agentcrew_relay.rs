use ai_gent_lib::relay_server::{build_router, RelayStore};
use std::path::PathBuf;

/// Default bind address keeps the relay local unless `--bind` explicitly exposes it.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";

/// Default SQLite file path for standalone relay persistence.
const DEFAULT_DB_PATH: &str = "agentcrew-relay.sqlite";

struct CliArgs {
    bind: String,
    db: PathBuf,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut bind = DEFAULT_BIND_ADDR.to_owned();
    let mut db = PathBuf::from(DEFAULT_DB_PATH);
    let mut iter = std::env::args().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--bind" => {
                let value = iter.next().ok_or_else(|| {
                    "参数 --bind 缺少监听地址（例如 127.0.0.1:8787）。".to_owned()
                })?;
                bind = value;
            }
            "--db" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "参数 --db 缺少数据库文件路径。".to_owned())?;
                db = PathBuf::from(value);
            }
            "-h" | "--help" => {
                println!(
                    "用法: agentcrew-relay [--bind <host:port>] [--db <path>]\n  --bind  监听地址（默认 {DEFAULT_BIND_ADDR}）\n  --db    SQLite 数据库路径（默认 {DEFAULT_DB_PATH}）"
                );
                std::process::exit(0);
            }
            other => {
                return Err(format!("不支持的命令行参数：{other}。"));
            }
        }
    }

    Ok(CliArgs { bind, db })
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("agentcrew-relay 启动失败：{error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let args = parse_args()?;
    let store = RelayStore::open(&args.db)?;
    let listener = tokio::net::TcpListener::bind(&args.bind)
        .await
        .map_err(|e| format!("无法绑定监听地址 {}：{e}", args.bind))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("无法读取监听地址：{e}"))?;
    println!("agentcrew-relay 已启动，监听 http://{local_addr}");
    axum::serve(listener, build_router(store))
        .await
        .map_err(|e| format!("Relay HTTP 服务异常退出：{e}"))
}

#[cfg(test)]
pub(crate) use ai_gent_lib::{relay_protocol, relay_server};

#[cfg(test)]
#[path = "../relay_server/tests.rs"]
mod relay_server_tests;
