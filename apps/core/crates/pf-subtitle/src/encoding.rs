//! 字幕编码检测与 UTF-8 归一。
//!
//! 字幕文件来源杂，常见 GBK / Big5 / UTF-16（带 BOM）。libmpv 与 WebVTT 都要求 UTF-8，
//! 落盘前统一转。判定顺序：BOM → UTF-8 严格 → GB18030（GBK/GB2312 超集）兜底。
//! 繁体 Big5 字幕主要来自中文社区源（assrt 等），首期 OpenSubtitles 以 UTF-8 为主，
//! 暂不引入不可靠的 GBK/Big5 字节启发式区分，避免把正文字节误判。

/// 把字幕原始字节归一成 UTF-8 字符串
pub fn decode_to_utf8(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return decode_with(encoding_rs::UTF_8, &bytes[3..]);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_with(encoding_rs::UTF_16LE, &bytes[2..]);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_with(encoding_rs::UTF_16BE, &bytes[2..]);
    }
    let (cow, _, had_errors) = encoding_rs::UTF_8.decode(bytes);
    if !had_errors {
        return cow.into_owned();
    }
    decode_with(encoding_rs::GB18030, bytes)
}

fn decode_with(enc: &'static encoding_rs::Encoding, bytes: &[u8]) -> String {
    let (cow, _, _) = enc.decode(bytes);
    cow.into_owned()
}

#[cfg(test)]
mod tests {
    use super::decode_to_utf8;

    #[test]
    fn utf8_passthrough() {
        assert_eq!(decode_to_utf8("你好 world".as_bytes()), "你好 world");
    }

    #[test]
    fn utf8_bom_stripped() {
        let mut b = vec![0xEF, 0xBB, 0xBF];
        b.extend_from_slice("字幕".as_bytes());
        assert_eq!(decode_to_utf8(&b), "字幕");
    }

    #[test]
    fn utf16_le_bom() {
        let mut b = vec![0xFF, 0xFE];
        for u in "字幕".encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_to_utf8(&b), "字幕");
    }

    #[test]
    fn utf16_be_bom() {
        let mut b = vec![0xFE, 0xFF];
        for u in "字幕".encode_utf16() {
            b.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_to_utf8(&b), "字幕");
    }

    #[test]
    fn gbk_fallback() {
        // "中文" 的 GBK 编码（非 UTF-8 合法序列）
        let gbk: [u8; 4] = [0xD6, 0xD0, 0xCE, 0xC4];
        assert_eq!(decode_to_utf8(&gbk), "中文");
    }
}
