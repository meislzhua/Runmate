use std::collections::VecDeque;
use std::sync::Mutex;

use chrono::Local;

/// 环形缓冲容量（doc/03-进程与日志.md §3）
pub const BUFFER_LINES: usize = 512;

/// 行前缀 `[HH:MM:SS]`
pub fn prefixed_now(line: &str) -> String {
    format!("[{}] {}", Local::now().format("%H:%M:%S"), line)
}

/// 追加一行到环形缓冲（超容量淘汰最旧）
pub fn push(buffer: &Mutex<VecDeque<String>>, line: String) {
    let mut buf = buffer.lock().unwrap();
    if buf.len() >= BUFFER_LINES {
        buf.pop_front();
    }
    buf.push_back(line);
}

/// 缓冲快照（日志窗口打开时回放）
pub fn snapshot(buffer: &Mutex<VecDeque<String>>) -> Vec<String> {
    buffer.lock().unwrap().iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::{BUFFER_LINES, prefixed_now, push, snapshot};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    // U-logbuf-01 缓冲超容量时淘汰最旧行
    // 边界：恰好达到容量时不淘汰
    #[test]
    fn buffer_evicts_oldest_beyond_capacity() {
        let buf = Mutex::new(VecDeque::new());
        for i in 0..(BUFFER_LINES + 10) {
            push(&buf, format!("line-{i}"));
        }
        let snap = snapshot(&buf);
        assert_eq!(snap.len(), BUFFER_LINES);
        assert_eq!(snap.first().unwrap(), "line-10");
        assert_eq!(snap.last().unwrap(), &format!("line-{}", BUFFER_LINES + 9));
    }

    // U-logbuf-02 行前缀为 [HH:MM:SS] 格式
    #[test]
    fn prefix_has_time_format() {
        let s = prefixed_now("hello");
        assert!(s.starts_with('[') && s.contains("] hello"), "got: {s}");
        let inner = s.trim_start_matches('[').split(']').next().unwrap();
        assert_eq!(inner.split(':').count(), 3);
    }
}
