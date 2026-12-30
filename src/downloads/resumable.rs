//! Resumable downloads for immutable assets with authoritative size and SHA-256.
//!
//! Partial files are keyed by the digest, never trusted as complete, and can
//! survive interruptions, app restarts, and transitions between approved sources.
//! The caller owns the task lifecycle and provides the configured HTTP client.

use crate::tasks::TaskStage;
use crate::tasks::task_manager::{ProgressUpdate, is_cancelled, reset_progress, update_progress};
use reqwest::{Client, Response, StatusCode, Url, header};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const ATTEMPTS: u32 = 3;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
const CANCELLED: &str = "下载已取消";

fn sidecar(path: &Path, suffix: &str) -> Result<PathBuf, String> {
    let name = path.file_name().ok_or("缺少下载文件名")?;
    let mut sidecar = name.to_os_string();
    sidecar.push(suffix);
    Ok(path.with_file_name(sidecar))
}

fn checked_source(url: &str) -> Result<Url, String> {
    let url = Url::parse(url).map_err(|_| "无效下载来源".to_owned())?;
    let secure = url.scheme() == "https";
    #[cfg(test)]
    let secure = secure || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1"));
    if !secure || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some()
    {
        return Err("无效下载来源".into());
    }
    Ok(url)
}

fn check_cancel(task_id: &str) -> Result<(), String> {
    if is_cancelled(task_id) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

async fn cancellation(task_id: &str) {
    while !is_cancelled(task_id) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn publish_position(
    task_id: &str,
    size: u64,
    position: u64,
    published: &mut u64,
    stage: TaskStage,
) {
    let previous = *published;
    if previous <= position {
        // A resumed attempt still has the same successfully received bytes:
        // avoid publishing a transient zero-progress frame on retries.
        update_progress(
            task_id,
            ProgressUpdate::advance(position - previous)
                .total(size)
                .stage(stage),
        );
    } else {
        // The server ignored Range or the prefix failed verification, so data
        // was genuinely discarded. Reset only in this case.
        reset_progress(task_id, Some(size), Some(stage));
        if position > 0 {
            update_progress(task_id, ProgressUpdate::advance(position));
        }
    }
    *published = position;
}

/// Lock the destination across workers and processes. Keep the tiny lock file
/// in place: deleting it could allow a waiter and a new opener to lock different
/// inodes on Unix.
async fn lock_destination(task_id: &str, path: &Path) -> Result<std::fs::File, String> {
    let lock_path = sidecar(path, ".download.lock")?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("创建下载锁失败：{e}"))?;
    loop {
        check_cancel(task_id)?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            Err(e) => return Err(format!("无法锁定下载文件：{e}")),
        }
    }
}

async fn file_size(path: &Path) -> Result<u64, String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.file_type().is_file() => Ok(metadata.len()),
        Ok(_) => Err("下载缓存不是普通文件".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.to_string()),
    }
}

async fn matches_file(
    path: &Path,
    task_id: &str,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<bool, String> {
    if file_size(path).await? != expected_size {
        return Ok(false);
    }
    let mut input = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?
        .take(expected_size + 1);
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check_cancel(task_id)?;
        let count = input.read(&mut buffer).await.map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(input.limit() == 1 && hex::encode(hash.finalize()) == expected_sha256)
}

async fn clear_partial(part: &Path) -> Result<(), String> {
    match tokio::fs::remove_file(part).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("清理错误下载缓存失败：{e}")),
    }
}

fn describe_http_error(error: reqwest::Error) -> String {
    // Do not include URLs, including escaped/signed redirects and credentials.
    if error.is_timeout() {
        "HTTP 请求超时"
    } else if error.is_connect() {
        "连接失败（检查网络或代理）"
    } else if error.is_body() {
        "响应体中断"
    } else if error.is_redirect() {
        "重定向失败"
    } else {
        "HTTP 请求失败"
    }
    .into()
}

fn response_range(response: &Response, start: u64, total: u64) -> Option<u64> {
    let value = response
        .headers()
        .get(header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    let (range, declared_total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let first = first.parse::<u64>().ok()?;
    let last = last.parse::<u64>().ok()?;
    if first != start
        || declared_total.parse::<u64>().ok()? != total
        || last < first
        || last >= total
    {
        return None;
    }
    last.checked_add(1)
}

#[derive(Debug)]
enum AttemptError {
    Retry(String),
    SourceUnavailable(StatusCode),
}

impl From<String> for AttemptError {
    fn from(value: String) -> Self {
        Self::Retry(value)
    }
}

impl From<&str> for AttemptError {
    fn from(value: &str) -> Self {
        Self::Retry(value.into())
    }
}
async fn transfer(
    client: &Client,
    url: &Url,
    part: &Path,
    task_id: &str,
    expected_size: u64,
    offset: u64,
    published: &mut u64,
) -> Result<(), AttemptError> {
    check_cancel(task_id)?;
    let mut request = client
        .get(url.clone())
        .timeout(REQUEST_TIMEOUT)
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::ACCEPT, "application/octet-stream");
    if offset > 0 {
        request = request.header(header::RANGE, format!("bytes={offset}-"));
    }
    let mut response = tokio::select! {
        _ = cancellation(task_id) => return Err(CANCELLED.into()),
        response = tokio::time::timeout(IDLE_TIMEOUT, request.send()) => {
            response.map_err(|_| "等待 HTTP 响应超时".to_owned())?.map_err(describe_http_error)?
        }
    };
    // Do not accept an insecure redirect even from an approved HTTPS origin.
    #[cfg(not(test))]
    if response.url().scheme() != "https" {
        return Err("拒绝不安全的 HTTP 重定向".into());
    }
    if response
        .headers()
        .get(header::CONTENT_ENCODING)
        .is_some_and(|encoding| encoding != "identity")
    {
        return Err("下载来源提供了不支持的内容编码".into());
    }

    // No representation identity is inferred from size or a mutable ETag.
    // The immutable digest uniquely identifies this partial file; final SHA-256
    // verification is mandatory after every successful transfer or cache hit.
    let (mut position, end) = match response.status() {
        StatusCode::OK => (0, expected_size), // Range ignored: restart, never append.
        StatusCode::PARTIAL_CONTENT => {
            let end = response_range(&response, offset, expected_size)
                .ok_or("下载来源返回无效 Content-Range")?;
            (offset, end)
        }
        StatusCode::RANGE_NOT_SATISFIABLE if offset > 0 => {
            // An incomplete pinned object cannot be satisfied by this response.
            // Restart on the next bounded attempt.
            clear_partial(part).await?;
            return Err("下载来源不接受续传范围，重新请求完整文件".into());
        }
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE => {
            return Err(AttemptError::SourceUnavailable(response.status()));
        }
        status => return Err(format!("HTTP {status}").into()),
    };
    if response
        .content_length()
        .is_some_and(|len| len != end - position)
    {
        return Err("下载来源返回的 Content-Length 与请求范围不符".into());
    }
    if position != offset {
        publish_position(
            task_id,
            expected_size,
            position,
            published,
            TaskStage::DOWNLOADING,
        );
    }
    let mut output = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(position == 0)
        .append(position > 0)
        .open(part)
        .await
        .map_err(|e| e.to_string())?;
    loop {
        let chunk = tokio::select! {
            _ = cancellation(task_id) => Err(CANCELLED.into()),
            chunk = tokio::time::timeout(IDLE_TIMEOUT, response.chunk()) => {
                match chunk {
                    Ok(result) => result.map_err(describe_http_error),
                    Err(_) => Err("下载来源停止响应".to_owned()),
                }
            }
        };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                // Tokio's asynchronous file writes can still be pending when
                // write_all returns. Flush before releasing the lock or trying
                // the next Range so metadata reflects a stable prefix.
                output.flush().await.map_err(|e| e.to_string())?;
                return Err(error.into());
            }
        };
        let Some(chunk) = chunk else { break };
        let count = chunk.len() as u64;
        if count > end - position {
            return Err("下载来源返回了超出请求范围的数据".into());
        }
        output.write_all(&chunk).await.map_err(|e| e.to_string())?;
        position += count;
        *published = position;
        update_progress(task_id, ProgressUpdate::advance(count));
    }
    output.flush().await.map_err(|e| e.to_string())?;
    if position != end || end != expected_size {
        return Err("下载尚未完成，保留已接收数据以续传".into());
    }
    Ok(())
}

pub(crate) async fn download(
    client: &Client,
    task_id: &str,
    urls: &[String],
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    if !(1..=16).contains(&urls.len())
        || expected_size == 0
        || expected_size == u64::MAX
        || !super::verified::valid_sha256(expected_sha256)
    {
        return Err("无效的下载文件大小、SHA-256 或下载来源".into());
    }
    let mut sources = Vec::new();
    for source in urls {
        let url = checked_source(source)?;
        if !sources.contains(&url) {
            sources.push(url);
        }
    }
    let directory = path.parent().ok_or("缺少下载目录")?;
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|e| e.to_string())?;
    let _lock = lock_destination(task_id, path).await?;
    check_cancel(task_id)?;
    reset_progress(task_id, Some(expected_size), Some(TaskStage::VERIFYING));
    let mut published = 0;
    if matches_file(path, task_id, expected_size, expected_sha256).await? {
        publish_position(
            task_id,
            expected_size,
            expected_size,
            &mut published,
            TaskStage::VERIFYING,
        );
        return Ok(());
    }
    let part = sidecar(path, &format!(".{expected_sha256}.part"))?;
    let mut failures: Vec<(String, u32)> = Vec::new();
    for source in sources {
        let origin = source.host_str().unwrap_or("未知来源");
        for attempt in 0..ATTEMPTS {
            check_cancel(task_id)?;
            let mut position = file_size(&part).await?;
            if position > expected_size {
                clear_partial(&part).await?;
                position = 0;
            }
            publish_position(
                task_id,
                expected_size,
                position,
                &mut published,
                TaskStage::DOWNLOADING,
            );
            let mut result = if position == expected_size {
                Ok(())
            } else {
                transfer(
                    client,
                    &source,
                    &part,
                    task_id,
                    expected_size,
                    position,
                    &mut published,
                )
                .await
            };
            check_cancel(task_id)?;
            // A transport error may occur after the final byte; hash the actual
            // file, not the outcome of individual HTTP requests.
            if file_size(&part).await? == expected_size {
                publish_position(
                    task_id,
                    expected_size,
                    expected_size,
                    &mut published,
                    TaskStage::VERIFYING,
                );
                if matches_file(&part, task_id, expected_size, expected_sha256).await? {
                    check_cancel(task_id)?;
                    let file = tokio::fs::OpenOptions::new()
                        .write(true)
                        .open(&part)
                        .await
                        .map_err(|e| e.to_string())?;
                    file.sync_all().await.map_err(|e| e.to_string())?;
                    drop(file);
                    check_cancel(task_id)?;
                    // Unix rename replaces atomically. Windows can also replace
                    // an existing ordinary file through std::fs::rename.
                    tokio::fs::rename(&part, path)
                        .await
                        .map_err(|e| format!("保存已校验文件失败：{e}"))?;
                    return Ok(());
                }
                clear_partial(&part).await?;
                result = Err("下载文件 SHA-256 不匹配，已丢弃错误缓存".into());
            }
            let (reason, retryable) = match result {
                Err(AttemptError::SourceUnavailable(status)) => (format!("HTTP {status}"), false),
                Err(AttemptError::Retry(reason)) => (reason, true),
                Ok(()) => ("下载尚未完成".into(), true),
            };
            tracing::warn!(source = origin, attempt = attempt + 1, reason = %reason, "校验下载未完成");
            let failure = format!("{origin}: {reason}");
            if let Some((_, count)) = failures.iter_mut().find(|(entry, _)| *entry == failure) {
                *count += 1;
            } else {
                failures.push((failure, 1));
            }
            if !retryable {
                break;
            }
            if attempt + 1 < ATTEMPTS {
                tokio::select! {
                    _ = cancellation(task_id) => return Err(CANCELLED.into()),
                    _ = tokio::time::sleep(Duration::from_millis(500 * (1 << attempt))) => {}
                }
            }
        }
    }
    let summary = failures
        .into_iter()
        .map(|(reason, count)| {
            if count > 1 {
                format!("{reason} ×{count}")
            } else {
                reason
            }
        })
        .collect::<Vec<_>>()
        .join("；");
    Err(format!("下载来源均未完成：{summary}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::task_manager::{TaskOptions, cancel_task, create_task, remove_task};
    use std::sync::{Arc, Mutex};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;

    const BODY: &[u8] = b"1234567890abcdefghijklmnopqrstuvwxyz";
    const PREFIX: usize = 9;

    fn digest() -> String {
        hex::encode(Sha256::digest(BODY))
    }

    async fn read_request(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut byte = [0; 1];
        while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 16384 {
            if stream.read(&mut byte).await.unwrap() == 0 {
                break;
            }
            bytes.push(byte[0]);
        }
        String::from_utf8(bytes).unwrap().to_ascii_lowercase()
    }

    async fn respond(stream: &mut TcpStream, head: &str, data: &[u8]) {
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(data).await.unwrap();
        stream.shutdown().await.unwrap();
    }

    #[derive(Clone, Copy)]
    enum SecondResponse {
        Resume,
        IgnoreRange,
        InvalidRange,
        WrongDigest,
    }

    async fn fixture(mode: SecondResponse) -> (String, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/asset", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                let number = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(request.clone());
                    seen.len()
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    BODY.len()
                );
                if number == 1 {
                    // Flush valid bytes but declare the full object: the first
                    // connection terminates in the middle of the HTTP body.
                    stream.write_all(header.as_bytes()).await.unwrap();
                    stream.write_all(&BODY[..PREFIX]).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    stream.shutdown().await.unwrap();
                    continue;
                }
                if request.contains("range: bytes=") {
                    let start = if matches!(mode, SecondResponse::InvalidRange) && number == 2 {
                        PREFIX + 1
                    } else {
                        PREFIX
                    };
                    if matches!(mode, SecondResponse::IgnoreRange) {
                        respond(&mut stream, &header, BODY).await;
                    } else {
                        let data = if matches!(mode, SecondResponse::WrongDigest) {
                            vec![b'!'; BODY.len() - start]
                        } else {
                            BODY[start..].to_vec()
                        };
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            start,
                            BODY.len() - 1,
                            BODY.len(),
                            data.len()
                        );
                        respond(&mut stream, &header, &data).await;
                    }
                } else {
                    respond(&mut stream, &header, BODY).await;
                }
            }
        });
        (url, requests, server)
    }

    fn client() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    async fn exercise(mode: SecondResponse, count: usize) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asset.tar.gz");
        let (url, requests, server) = fixture(mode).await;
        let urls = [url];
        let client = client();
        let test_id = "resumable-test";
        download(&client, test_id, &urls, &path, BODY.len() as u64, &digest())
            .await
            .unwrap();
        assert_eq!(tokio::fs::read(&path).await.unwrap(), BODY);
        assert!(
            !sidecar(&path, &format!(".{}.part", digest()))
                .unwrap()
                .exists()
        );
        let seen = requests.lock().unwrap().clone();
        assert_eq!(seen.len(), count);
        assert!(seen[0].contains("accept-encoding: identity"));
        assert!(seen[0].contains("accept: application/octet-stream"));
        assert!(!seen[0].contains("range: bytes="));
        assert!(seen[1].contains(&format!("range: bytes={PREFIX}-")));
        if matches!(mode, SecondResponse::WrongDigest) {
            assert!(!seen[2].contains("range: bytes="));
        }
        // Completed verified cache must not query the network again.
        download(&client, test_id, &urls, &path, BODY.len() as u64, &digest())
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), count);
        server.abort();
    }

    #[test]
    fn resume_does_not_publish_zero_progress_for_an_existing_prefix() {
        use crate::tasks::task_manager::{snapshot_arc, subscribe_task_updates};
        let task = create_task(TaskOptions::new(
            "resumable-progress-fixture",
            TaskStage::READY,
        ))
        .unwrap();
        let mut published = 0;
        publish_position(&task, 100, 40, &mut published, TaskStage::DOWNLOADING);
        let mut events = subscribe_task_updates();
        publish_position(&task, 100, 40, &mut published, TaskStage::DOWNLOADING);
        publish_position(&task, 100, 60, &mut published, TaskStage::VERIFYING);
        while let Ok(snapshot) = events.try_recv() {
            if snapshot.id.as_ref() == task.as_str() {
                assert!(snapshot.done >= 40, "retry emitted regressed progress");
            }
        }
        assert_eq!(snapshot_arc(&task).unwrap().done, 60);
        // A 200 response ignoring Range genuinely discards the prefix.
        publish_position(&task, 100, 0, &mut published, TaskStage::DOWNLOADING);
        assert_eq!(snapshot_arc(&task).unwrap().done, 0);
        cancel_task(&task);
        remove_task(&task);
    }

    #[tokio::test]
    async fn interrupted_body_resumes_only_missing_bytes() {
        exercise(SecondResponse::Resume, 2).await;
    }

    #[tokio::test]
    async fn ignored_range_restarts_without_appending() {
        exercise(SecondResponse::IgnoreRange, 2).await;
    }

    #[tokio::test]
    async fn malformed_range_never_appends_wrong_bytes() {
        exercise(SecondResponse::InvalidRange, 3).await;
    }

    #[tokio::test]
    async fn digest_mismatch_rejects_partial_and_retries_whole_object() {
        exercise(SecondResponse::WrongDigest, 3).await;
    }

    #[tokio::test]
    async fn resume_an_existing_partial_on_a_different_source_after_416() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asset");
        let digest = digest();
        let part = sidecar(&path, &format!(".{digest}.part")).unwrap();
        std::fs::write(&part, &BODY[..PREFIX]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/asset", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            assert!(request.contains(&format!("range: bytes={PREFIX}-")));
            let head = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                BODY.len()
            );
            respond(&mut stream, &head, b"").await;
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(!read_request(&mut stream).await.contains("range: bytes="));
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                BODY.len()
            );
            respond(&mut stream, &head, BODY).await;
        });
        download(
            &client(),
            "resume-416",
            &[url],
            &path,
            BODY.len() as u64,
            &digest,
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
    }

    #[tokio::test]
    async fn alternate_source_can_resume_pinned_bytes_without_trusting_unverified_final() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asset");
        std::fs::write(&path, vec![0; BODY.len()]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fallback = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let urls = [
            format!("http://{}/asset", listener.local_addr().unwrap()),
            format!("http://{}/asset", fallback.local_addr().unwrap()),
        ];
        let server = tokio::spawn(async move {
            for number in 0..ATTEMPTS {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                if number == 0 {
                    assert!(!request.contains("range: bytes="));
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    stream.write_all(head.as_bytes()).await.unwrap();
                    stream.write_all(&BODY[..PREFIX]).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    stream.shutdown().await.unwrap();
                } else {
                    assert!(request.contains(&format!("range: bytes={PREFIX}-")));
                    respond(&mut stream, "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", b"").await;
                }
            }
            let (mut stream, _) = fallback.accept().await.unwrap();
            assert!(
                read_request(&mut stream)
                    .await
                    .contains(&format!("range: bytes={PREFIX}-"))
            );
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                PREFIX,
                BODY.len() - 1,
                BODY.len(),
                BODY.len() - PREFIX
            );
            respond(&mut stream, &head, &BODY[PREFIX..]).await;
        });
        download(
            &client(),
            "resume-alt",
            &urls,
            &path,
            BODY.len() as u64,
            &digest(),
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
    }

    #[tokio::test]
    async fn forbidden_source_switches_immediately_and_preserves_partial() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asset");
        let digest = digest();
        std::fs::write(
            sidecar(&path, &format!(".{digest}.part")).unwrap(),
            &BODY[..PREFIX],
        )
        .unwrap();
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fallback = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let urls = [
            format!("http://{}/asset", first.local_addr().unwrap()),
            format!("http://{}/asset", fallback.local_addr().unwrap()),
        ];
        let server = tokio::spawn(async move {
            let (mut stream, _) = first.accept().await.unwrap();
            assert!(
                read_request(&mut stream)
                    .await
                    .contains(&format!("range: bytes={PREFIX}-"))
            );
            respond(
                &mut stream,
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                b"",
            )
            .await;
            // Leave first listener open but unserviced; retrying 403 rather than
            // immediately moving to the next source will stall the test.
            let (mut stream, _) = fallback.accept().await.unwrap();
            assert!(
                read_request(&mut stream)
                    .await
                    .contains(&format!("range: bytes={PREFIX}-"))
            );
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                PREFIX,
                BODY.len() - 1,
                BODY.len(),
                BODY.len() - PREFIX
            );
            respond(&mut stream, &head, &BODY[PREFIX..]).await;
        });
        tokio::time::timeout(
            Duration::from_secs(5),
            download(
                &client(),
                "resume-403",
                &urls,
                &path,
                BODY.len() as u64,
                &digest,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
    }

    #[tokio::test]
    async fn concurrent_workers_share_verified_destination() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asset");
        let (url, requests, server) = fixture(SecondResponse::Resume).await;
        let urls = [url];
        let client = client();
        let digest = digest();
        let (a, b) = tokio::join!(
            download(&client, "test-a", &urls, &path, BODY.len() as u64, &digest),
            download(&client, "test-b", &urls, &path, BODY.len() as u64, &digest),
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 2);
        assert_eq!(std::fs::read(path).unwrap(), BODY);
        server.abort();
    }

    #[tokio::test]
    async fn cancel_while_waiting_for_body_keeps_partial_for_next_download() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("asset");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/asset", listener.local_addr().unwrap());
        let task = create_task(TaskOptions::new(
            "resumable-cancel-fixture",
            TaskStage::READY,
        ))
        .unwrap();
        let worker_task = task.clone();
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                BODY.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&BODY[..PREFIX]).await.unwrap();
            let _ = sent_tx.send(());
            tokio::time::sleep(Duration::from_secs(15)).await;
        });
        let cancel = tokio::spawn(async move {
            sent_rx.await.unwrap();
            // Allow the bytes to reach the downloader before cancelling.
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel_task(&worker_task);
        });
        let result = download(
            &client(),
            &task,
            &[url],
            &path,
            BODY.len() as u64,
            &digest(),
        )
        .await;
        cancel.await.unwrap();
        server.abort();
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(sidecar(&path, &format!(".{}.part", digest())).unwrap()).unwrap(),
            &BODY[..PREFIX]
        );
        remove_task(&task);
    }
}
