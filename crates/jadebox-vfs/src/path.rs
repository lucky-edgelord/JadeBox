//! Lexical path handling. No driver ever sees `.` or `..`.

use crate::{VfsError, VfsResult};

/// Resolve `path` against `cwd` and normalize lexically.
/// `..` at the root stays at the root, as on Linux.
pub fn resolve(cwd: &str, path: &str) -> VfsResult<String> {
    if path.is_empty() {
        return Err(VfsError::InvalidPath(String::new()));
    }
    if path.contains('\0') {
        return Err(VfsError::InvalidPath(path.replace('\0', "\\0")));
    }
    let joined = if path.starts_with('/') { path.to_string() } else { format!("{}/{}", cwd, path) };
    Ok(normalize(&joined))
}

/// Normalize an absolute path: collapse `//`, `.`, `..`; no trailing slash.
pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        let mut out = String::with_capacity(path.len());
        for p in parts {
            out.push('/');
            out.push_str(p);
        }
        out
    }
}

/// Parent of a normalized absolute path (`/` for top-level entries and root).
pub fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}

/// Final component (`""` for root).
pub fn file_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// Join a normalized directory and a single name.
pub fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{}", name)
    } else {
        format!("{}/{}", dir, name)
    }
}

/// True if `path` equals `prefix` or lies under it (both normalized).
pub fn is_within(path: &str, prefix: &str) -> bool {
    prefix == "/" || path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes() {
        assert_eq!(normalize("/a/./b//c/../d/"), "/a/b/d");
        assert_eq!(normalize("/../../etc"), "/etc");
        assert_eq!(normalize("/"), "/");
        assert_eq!(resolve("/home/u", "../x").unwrap(), "/home/x");
        assert_eq!(resolve("/w", "/abs").unwrap(), "/abs");
        assert!(resolve("/", "").is_err());
        assert!(resolve("/", "a\0b").is_err());
    }

    #[test]
    fn helpers() {
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
        assert_eq!(file_name("/a/b"), "b");
        assert_eq!(join("/", "x"), "/x");
        assert!(is_within("/mnt/ram/x", "/mnt/ram"));
        assert!(!is_within("/mnt/ramdisk", "/mnt/ram"));
        assert!(is_within("/anything", "/"));
    }
}
