//! pf-core 桌面独立进程入口：启动库内核，并按端口发现协议把端口与 token 打到 stdout。
//! Android 端由 Tauri 壳直接调用 `pf_core::start`，不经过本入口。

use std::io::Write as _;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    // P67：MP4 多进程下载子进程模式（由主进程以 `--download-worker` 拉起）
    if std::env::args().any(|a| a == "--download-worker") {
        return pf_engine::run_download_worker().await;
    }
    let config = pf_core::CoreConfig::new(pf_core::default_data_root());
    let handle = pf_core::start(config).await.map_err(|e| {
        eprintln!("[pf-core] {e}");
        std::io::Error::new(std::io::ErrorKind::Other, e)
    })?;

    // 端口发现协议：stdout 打印（println 行缓冲，另显式 flush 双保险）
    println!("PF_CORE_PORT={}", handle.rpc_port);
    println!("PF_PROXY_PORT={}", handle.proxy_port);
    println!("PF_CORE_TOKEN={}", handle.rpc_token);
    std::io::stdout().flush().ok();

    std::future::pending::<()>().await;
    Ok(())
}
