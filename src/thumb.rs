use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn md5_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for b in word.to_le_bytes() {
            out.push_str(&format!("{b:02x}"));
        }
    }
    out
}

pub fn file_uri(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut out = String::from("file://");
    for &b in bytes {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn thumb_cache_path(path: &Path) -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::index::home_dir().join(".cache"));
    let hash = md5_hex(file_uri(path).as_bytes());
    cache
        .join("thumbnails")
        .join("large")
        .join(format!("{hash}.png"))
}

pub fn cached_thumb(path: &Path) -> Option<String> {
    let dest = thumb_cache_path(path);
    let src_m = fs::metadata(path).ok()?.modified().ok()?;
    let dst_m = fs::metadata(&dest).ok()?.modified().ok()?;
    if dst_m >= src_m {
        Some(dest.to_string_lossy().to_string())
    } else {
        None
    }
}

pub fn can_thumb(kind: &str) -> bool {
    matches!(kind, "image" | "screenshot" | "pdf")
}

pub fn ensure_thumb(path: &Path, kind: &str) -> Option<String> {
    if !can_thumb(kind) || !path.is_file() {
        return None;
    }
    if let Some(hit) = cached_thumb(path) {
        return Some(hit);
    }
    let dest = thumb_cache_path(path);
    let parent = dest.parent()?;
    fs::create_dir_all(parent).ok()?;
    let pid = std::process::id();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    if kind == "pdf" {
        let prefix = parent.join(format!(".kura-pdf-{pid}-{stamp}"));
        let status = Command::new("pdftoppm")
            .args([
                "-png",
                "-f",
                "1",
                "-l",
                "1",
                "-scale-to",
                "512",
                "-singlefile",
            ])
            .arg(path)
            .arg(&prefix)
            .status()
            .ok()?;
        let rendered = PathBuf::from(format!("{}.png", prefix.display()));
        if status.success() && rendered.is_file() {
            if fs::rename(&rendered, &dest).is_ok() {
                return Some(dest.to_string_lossy().to_string());
            }
            let _ = fs::remove_file(&rendered);
        }
        return None;
    }

    let tmp = parent.join(format!(".kura-img-{pid}-{stamp}.png"));
    let vips_ok = Command::new("vipsthumbnail")
        .arg(path)
        .args(["--size", "512x512", "-o"])
        .arg(format!("{}[Q=85]", tmp.display()))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if vips_ok && tmp.is_file() {
        if fs::rename(&tmp, &dest).is_ok() {
            return Some(dest.to_string_lossy().to_string());
        }
        let _ = fs::remove_file(&tmp);
    }

    let magick_ok = Command::new("magick")
        .arg(path)
        .args(["-thumbnail", "512x512>", "-auto-orient"])
        .arg(&tmp)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if magick_ok && tmp.is_file() {
        if fs::rename(&tmp, &dest).is_ok() {
            return Some(dest.to_string_lossy().to_string());
        }
        let _ = fs::remove_file(&tmp);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"file:///home/user/My%20File.png"),
            "7cb3d706e2564f1053677918c4adee87"
        );
    }

    #[test]
    fn file_uri_encodes_spaces() {
        assert_eq!(
            file_uri(Path::new("/home/user/My File.png")),
            "file:///home/user/My%20File.png"
        );
    }
}
