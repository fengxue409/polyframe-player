//! 源探测：给定采集站剧集地址，判定是否可播并尽力解析「最高支持的分辨率」。
//!
//! 解析路径：
//!  - HLS master（`#EXT-X-STREAM-INF`）：取全部 variant 的 `RESOLUTION` 最高高度；
//!    同时探测最高码率档的 media playlist + 首分片，确认源确实能出流。
//!  - HLS media（单档）：探测首分片，AES-128 先解密，再从 TS 的 H.264/HEVC SPS
//!    或 fMP4 的 `tkhd` 读出编码宽高（单档 m3u8 没有 RESOLUTION 标签）。
//!  - MP4 直链：`probe_mp4` 验证可播，尽力从头部 `tkhd` 读宽高。
//!  - 播放页（HTML）：扫描页面内嵌 m3u8/mp4，逐个尝试。

use crate::{
    crypto, extract_from_page, fetch_text, looks_like_media_url, parse_master, parse_media,
    probe_mp4, MediaIR, Segment,
};
use reqwest::Client;

/// 单源探测结果
#[derive(Debug, Clone)]
pub struct MediaProbe {
    /// 最高支持高度（如 1080）
    pub max_height: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// 规范化分辨率文本，如 `1920x1080`
    pub resolution: Option<String>,
    /// `hls-master` / `hls-media` / `mp4`
    pub kind: String,
    /// 实际探测到的媒体地址（播放页提取后的直链）
    pub resolved_url: String,
}

impl MediaProbe {
    fn new(kind: &str, resolved_url: &str) -> Self {
        Self {
            max_height: None,
            width: None,
            height: None,
            resolution: None,
            kind: kind.to_string(),
            resolved_url: resolved_url.to_string(),
        }
    }

    fn with_size(mut self, w: u32, h: u32) -> Self {
        if w > 0 && h > 0 {
            self.width = Some(w);
            self.height = Some(h);
            self.max_height = Some(h);
            self.resolution = Some(format!("{w}x{h}"));
        }
        self
    }
}

/// 探测首分片头部字节上限（TS 的 PAT/PMT/SPS 都在前几百 KB 内）
const SEGMENT_PREFIX: usize = 512 * 1024;

/// 入口：剧集地址可能是媒体直链，也可能是播放页（HTML）。
pub async fn probe_media(client: &Client, url: &str) -> Result<MediaProbe, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("空地址".into());
    }
    if looks_like_media_url(url) {
        return probe_direct(client, url).await;
    }
    let cands = extract_from_page(client, url).await?;
    if cands.is_empty() {
        return Err("页面未发现可播放的媒体地址".into());
    }
    let mut last = String::new();
    for c in cands.iter().take(5) {
        match probe_direct(client, c).await {
            Ok(p) => return Ok(p),
            Err(e) => last = format!("{c}: {e}"),
        }
    }
    Err(format!("页面内媒体地址均不可用（{last}）"))
}

/// 探测一个媒体地址：先判清单/文件是否可播，再尽力取分辨率。
async fn probe_direct(client: &Client, url: &str) -> Result<MediaProbe, String> {
    let text = fetch_text(client, url).await?;
    let head = text.trim_start_matches('\u{feff}').trim_start();
    if text.contains("#EXT-X-STREAM-INF") {
        let variants = parse_master(&text, url)?;
        // 最高档：按 RESOLUTION 高度优先，其次码率
        let mut best: Option<(u32, u32)> = None;
        let mut best_bw: u64 = 0;
        for v in &variants {
            let Some((w, h)) = v.resolution.as_deref().and_then(parse_res) else {
                continue;
            };
            let bw = v.bandwidth.unwrap_or(0);
            let better = match best {
                None => true,
                Some((_, bh)) => h > bh || (h == bh && bw > best_bw),
            };
            if better {
                best = Some((w, h));
                best_bw = bw;
            }
        }
        // 验证最高码率档的 media playlist + 首分片确实能出流
        let top = variants
            .iter()
            .max_by_key(|v| (v.bandwidth.unwrap_or(0), v.resolution.is_some()))
            .ok_or("master playlist 无可用 variant")?;
        let vtext = fetch_text(client, &top.uri).await?;
        let ir = parse_media(&vtext, &top.uri)?;
        let seg_res = probe_ir(client, &ir).await?;
        let mut out = MediaProbe::new("hls-master", &top.uri);
        if let Some((w, h)) = best.or(seg_res) {
            out = out.with_size(w, h);
        }
        return Ok(out);
    }
    if head.starts_with("#EXTM3U") {
        let ir = parse_media(&text, url)?;
        let seg_res = probe_ir(client, &ir).await?;
        let mut out = MediaProbe::new("hls-media", url);
        if let Some((w, h)) = seg_res {
            out = out.with_size(w, h);
        }
        return Ok(out);
    }
    // MP4 直链：probe_mp4 验证 206 + 首块，再从头部 tkhd 尽力读宽高
    if url.to_ascii_lowercase().split(['?', '#']).next().unwrap_or("").ends_with(".mp4") {
        probe_mp4(client, url).await?;
        let mut out = MediaProbe::new("mp4", url);
        if let Ok(bytes) = fetch_prefix(client, url, SEGMENT_PREFIX).await {
            if let Some((w, h)) = mp4_resolution(&bytes) {
                out = out.with_size(w, h);
            }
        }
        return Ok(out);
    }
    Err("响应不是可播放的媒体清单".into())
}

/// 探测 HLS media playlist 的首分片：验证可下载 + 解出编码分辨率（失败不算源不可用，
/// 只要清单有效就算可播；分辨率取不到返回 None）。
async fn probe_ir(client: &Client, ir: &MediaIR) -> Result<Option<(u32, u32)>, String> {
    let seg = ir
        .tracks
        .iter()
        .flat_map(|t| t.segments.iter())
        .next()
        .ok_or("播放列表没有分片")?;
    let mut bytes = fetch_prefix(client, &seg.uri, SEGMENT_PREFIX).await?;
    let _ = decrypt_segment_prefix(client, seg, &mut bytes).await;
    if let Some(map) = &ir.map_uri {
        if let Ok(init) = fetch_prefix(client, map, 256 * 1024).await {
            if let Some(res) = mp4_resolution(&init).or_else(|| mp4_resolution(&bytes)) {
                return Ok(Some(res));
            }
        }
        return Ok(ts_resolution(&bytes).or_else(|| mp4_resolution(&bytes)));
    }
    Ok(ts_resolution(&bytes).or_else(|| mp4_resolution(&bytes)))
}

/// AES-128 分片：抓 key 并按块解密前缀。返回 None 表示无需/无法解密（调用方继续按原样尝试）。
async fn decrypt_segment_prefix(
    client: &Client,
    seg: &Segment,
    bytes: &mut Vec<u8>,
) -> Option<()> {
    let key = seg.key.as_ref()?;
    let method = key.method.to_ascii_uppercase();
    if !method.contains("AES-128") || method.contains("SAMPLE") {
        return None;
    }
    let resp = client.get(&key.uri).send().await.ok()?;
    let kb = resp.bytes().await.ok()?;
    if kb.len() < 16 {
        return None;
    }
    let mut key16 = [0u8; 16];
    key16.copy_from_slice(&kb[..16]);
    let iv = crypto::iv_from(key.iv.as_deref(), seg.seq).ok()?;
    let plain = crypto::decrypt_aes128_blocks(bytes, &key16, &iv).ok()?;
    *bytes = plain;
    Some(())
}

/// 抓 URL 的前 `limit` 字节（优先 Range；服务端忽略 Range 也只读够就停）。
async fn fetch_prefix(client: &Client, url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let resp = client
        .get(url)
        .header("Range", format!("bytes=0-{}", limit.saturating_sub(1)))
        .send()
        .await
        .map_err(|e| format!("请求失败 {url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() && status.as_u16() != 206 {
        return Err(format!("HTTP {} {url}", status.as_u16()));
    }
    let mut resp = resp;
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(256 * 1024));
    while out.len() < limit {
        match resp.chunk().await {
            Ok(Some(c)) => {
                let take = (limit - out.len()).min(c.len());
                out.extend_from_slice(&c[..take]);
                if take < c.len() {
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return Err(format!("读取中断 {url}: {e}")),
        }
    }
    if out.is_empty() {
        return Err(format!("响应为空 {url}"));
    }
    Ok(out)
}

fn parse_res(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.trim().split_once(['x', 'X'])?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

// ---------- TS / H.264 / HEVC / fMP4 分辨率解析 ----------

/// 解析 TS 分片：PAT → PMT → 视频 ES → H.264/HEVC SPS 宽高。
pub fn ts_resolution(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 188 {
        return None;
    }
    // 对齐 TS 包边界：找连续两个 0x47（间隔 188）
    let mut start = None;
    for off in 0..188.min(data.len()) {
        if off + 188 < data.len() && data[off] == 0x47 && data[off + 188] == 0x47 {
            start = Some(off);
            break;
        }
    }
    let mut i = start?;
    let mut pmt_pid: Option<u16> = None;
    let mut video_pid: Option<u16> = None;
    let mut video_type: u8 = 0;
    let mut es: Vec<u8> = Vec::new();
    while i + 188 <= data.len() {
        let p = &data[i..i + 188];
        i += 188;
        if p[0] != 0x47 {
            continue;
        }
        let pid = (((p[1] & 0x1f) as u16) << 8) | p[2] as u16;
        let pusi = p[1] & 0x40 != 0;
        let afc = (p[3] >> 4) & 3;
        let mut pos = 4usize;
        if afc & 2 != 0 {
            if pos >= 188 {
                continue;
            }
            pos = 5 + p[4] as usize;
        }
        if afc & 1 == 0 || pos >= 188 {
            continue;
        }
        let pay = &p[pos..];
        if pid == 0 {
            if let Some(sec) = psi_section(pay) {
                if sec.len() >= 12 && sec[0] == 0x00 {
                    let slen = (((sec[1] & 0x0f) as usize) << 8) | sec[2] as usize;
                    let end = (3 + slen).min(sec.len()).saturating_sub(4);
                    let mut j = 8;
                    while j + 4 <= end {
                        let prog = ((sec[j] as u16) << 8) | sec[j + 1] as u16;
                        let ppid = (((sec[j + 2] & 0x1f) as u16) << 8) | sec[j + 3] as u16;
                        if prog != 0 {
                            pmt_pid = Some(ppid);
                            break;
                        }
                        j += 4;
                    }
                }
            }
        } else if Some(pid) == pmt_pid {
            if let Some(sec) = psi_section(pay) {
                if sec.len() >= 16 && sec[0] == 0x02 {
                    let slen = (((sec[1] & 0x0f) as usize) << 8) | sec[2] as usize;
                    let end = (3 + slen).min(sec.len()).saturating_sub(4);
                    let pil = (((sec[10] & 0x0f) as usize) << 8) | sec[11] as usize;
                    let mut j = 12 + pil;
                    while j + 5 <= end {
                        let st = sec[j];
                        let epid = (((sec[j + 1] & 0x1f) as u16) << 8) | sec[j + 2] as u16;
                        let eil = (((sec[j + 3] & 0x0f) as usize) << 8) | sec[j + 4] as usize;
                        if matches!(st, 0x1b | 0x24) {
                            video_pid = Some(epid);
                            video_type = st;
                            break;
                        }
                        j += 5 + eil;
                    }
                }
            }
        } else if Some(pid) == video_pid {
            if pusi {
                if pay.len() >= 9 && pay[0] == 0 && pay[1] == 0 && pay[2] == 1 {
                    let hlen = pay[8] as usize;
                    let st = 9 + hlen;
                    if st < pay.len() {
                        es.extend_from_slice(&pay[st..]);
                    }
                }
            } else {
                es.extend_from_slice(pay);
            }
            if es.len() > 512 * 1024 {
                break;
            }
        }
    }
    match video_type {
        0x1b => h264_sps_resolution(&es),
        0x24 => hevc_sps_resolution(&es),
        _ => None,
    }
}

/// PSI section：跳过 pointer_field，返回 section 切片
fn psi_section(pay: &[u8]) -> Option<&[u8]> {
    if pay.is_empty() {
        return None;
    }
    let ptr = pay[0] as usize;
    if 1 + ptr >= pay.len() {
        return None;
    }
    Some(&pay[1 + ptr..])
}

fn find_nal(es: &[u8], want: u8, hevc: bool) -> Option<Vec<u8>> {
    let mut i = 0usize;
    while i + 4 < es.len() {
        let st = if es[i] == 0 && es[i + 1] == 0 && es[i + 2] == 1 {
            i + 3
        } else if es[i] == 0 && es[i + 1] == 0 && es[i + 2] == 0 && es[i + 3] == 1 {
            i + 4
        } else {
            i += 1;
            continue;
        };
        if st >= es.len() {
            break;
        }
        let nt = if hevc { (es[st] >> 1) & 0x3f } else { es[st] & 0x1f };
        let mut j = st + 1;
        while j + 3 < es.len() {
            if es[j] == 0
                && es[j + 1] == 0
                && (es[j + 2] == 1 || (es[j + 2] == 0 && es[j + 3] == 1))
            {
                break;
            }
            j += 1;
        }
        if nt == want {
            return Some(es[st..j].to_vec());
        }
        i = j;
    }
    None
}

/// 去掉防竞争字节 00 00 03 → 00 00
fn remove_epb(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0usize;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }
    fn bits(&mut self, n: usize) -> Option<u32> {
        if n == 0 || self.bit + n > self.data.len() * 8 {
            return if n == 0 && self.bit <= self.data.len() * 8 {
                Some(0)
            } else {
                None
            };
        }
        let mut v = 0u32;
        for _ in 0..n {
            let b = (self.data[self.bit / 8] >> (7 - (self.bit % 8))) & 1;
            v = (v << 1) | b as u32;
            self.bit += 1;
        }
        Some(v)
    }
    fn flag(&mut self) -> Option<bool> {
        Some(self.bits(1)? == 1)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut z = 0usize;
        while self.bits(1)? == 0 {
            z += 1;
            if z > 31 {
                return None;
            }
        }
        if z == 0 {
            return Some(0);
        }
        let v = self.bits(z)?;
        Some((1u32 << z) - 1 + v)
    }
    fn se(&mut self) -> Option<i32> {
        let u = self.ue()?;
        let v = ((u + 1) / 2) as i32;
        Some(if u % 2 == 0 { -v } else { v })
    }
}

fn h264_sps_resolution(es: &[u8]) -> Option<(u32, u32)> {
    let nal = find_nal(es, 7, false)?;
    if nal.len() < 4 {
        return None;
    }
    let rbsp = remove_epb(&nal[1..]);
    let mut br = BitReader::new(&rbsp);
    let profile = br.bits(8)?;
    br.bits(8)?;
    br.bits(8)?;
    br.ue()?; // sps_id
    let mut chroma_format_idc = 1u32;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma_format_idc = br.ue()?;
        if chroma_format_idc == 3 {
            br.flag()?;
        }
        br.ue()?; // bit_depth_luma_minus8
        br.ue()?; // bit_depth_chroma_minus8
        br.flag()?; // qpprime_y_zero_transform_bypass_flag
        if br.flag()? {
            let n = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..n {
                if br.flag()? {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last = 8i32;
                    let mut next = 8i32;
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + br.se()? + 256) % 256;
                            last = next;
                        }
                    }
                }
            }
        }
    }
    br.ue()?; // log2_max_frame_num_minus4
    let poc = br.ue()?;
    if poc == 0 {
        br.ue()?;
    } else if poc == 1 {
        br.flag()?;
        br.se()?;
        br.se()?;
        let n = br.ue()?;
        for _ in 0..n.min(256) {
            br.se()?;
        }
    }
    br.ue()?; // max_num_ref_frames
    br.flag()?; // gaps_in_frame_num_value_allowed_flag
    let w_mbs = br.ue()?.checked_add(1)?;
    let h_units = br.ue()?.checked_add(1)?;
    let frame_mbs_only = br.flag()?;
    if !frame_mbs_only {
        br.flag()?;
    }
    br.flag()?; // direct_8x8_inference_flag
    let (mut cl, mut cr, mut ct, mut cb) = (0u32, 0u32, 0u32, 0u32);
    if br.flag()? {
        cl = br.ue()?;
        cr = br.ue()?;
        ct = br.ue()?;
        cb = br.ue()?;
    }
    let (sw, sh) = match chroma_format_idc {
        1 => (2u32, 2u32),
        2 => (2u32, 1u32),
        _ => (1u32, 1u32),
    };
    let field_mul = if frame_mbs_only { 1u32 } else { 2u32 };
    let width = w_mbs * 16 - (cl + cr) * sw;
    let height = field_mul * h_units * 16 - (ct + cb) * sh * field_mul;
    (width > 0 && height > 0).then_some((width, height))
}

fn hevc_sps_resolution(es: &[u8]) -> Option<(u32, u32)> {
    let nal = find_nal(es, 33, true)?;
    if nal.len() < 4 {
        return None;
    }
    let rbsp = remove_epb(&nal[2..]);
    let mut br = BitReader::new(&rbsp);
    br.bits(4)?; // sps_video_parameter_set_id
    let max_sub = br.bits(3)?;
    br.flag()?; // sps_temporal_id_nesting_flag
    // profile_tier_level(1, max_sub)
    br.bits(2)?;
    br.bits(1)?;
    br.bits(5)?;
    br.bits(32)?;
    br.bits(4)?;
    br.bits(43)?;
    br.bits(8)?;
    if max_sub > 0 {
        let mut prof = [false; 8];
        let mut lvl = [false; 8];
        for i in 0..max_sub as usize {
            prof[i] = br.flag()?;
            lvl[i] = br.flag()?;
        }
        for _ in max_sub..8 {
            br.bits(2)?;
        }
        for i in 0..max_sub as usize {
            if prof[i] {
                br.bits(2)?;
                br.bits(1)?;
                br.bits(5)?;
                br.bits(32)?;
                br.bits(4)?;
                br.bits(43)?;
            }
            if lvl[i] {
                br.bits(8)?;
            }
        }
    }
    br.ue()?; // sps_seq_parameter_set_id
    let chroma = br.ue()?;
    if chroma == 3 {
        br.flag()?;
    }
    let w = br.ue()?;
    let h = br.ue()?;
    let mut width = w;
    let mut height = h;
    if br.flag()? {
        let l = br.ue()?;
        let r = br.ue()?;
        let t = br.ue()?;
        let b = br.ue()?;
        let (sw, sh) = match chroma {
            1 => (2u32, 2u32),
            2 => (2u32, 1u32),
            _ => (1u32, 1u32),
        };
        width = w.saturating_sub((l + r) * sw);
        height = h.saturating_sub((t + b) * sh);
    }
    (width > 0 && height > 0).then_some((width, height))
}

/// 从 MP4 / fMP4 init 段里找 `tkhd` 盒子的 width/height（16.16 定点）
pub fn mp4_resolution(data: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    while i + 92 <= data.len() {
        if &data[i..i + 4] == b"tkhd" {
            let version = data[i + 4];
            let (w_off, h_off) = if version == 1 { (92usize, 96usize) } else { (80usize, 84usize) };
            if i + h_off + 4 <= data.len() {
                let w = u32::from_be_bytes(data[i + w_off..i + w_off + 4].try_into().ok()?) >> 16;
                let h = u32::from_be_bytes(data[i + h_off..i + h_off + 4].try_into().ok()?) >> 16;
                if w > 0 && h > 0 && w <= 16384 && h <= 16384 {
                    return Some((w, h));
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resolution_text() {
        assert_eq!(parse_res("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_res("bad"), None);
    }

    #[test]
    fn parses_h264_sps() {
        // 实测单档源 SPS：1920x960
        let sps = hex("67640028acd94078079b016a020202800000030080000018078c18cb");
        // 构造带 start code 的 ES
        let mut es = vec![0, 0, 0, 1];
        es.extend_from_slice(&sps);
        es.extend_from_slice(&[0, 0, 0, 1, 0x68]);
        assert_eq!(h264_sps_resolution(&es), Some((1920, 960)));
    }

    #[test]
    fn parses_tkhd_width_height() {
        // 手工构造一个 v0 tkhd 盒子：type 在 i=4，width 在 i+80，height 在 i+84
        let mut buf = vec![0u8; 120];
        buf[4..8].copy_from_slice(b"tkhd");
        buf[8] = 0; // version 0
        buf[84..88].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        buf[88..92].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        assert_eq!(mp4_resolution(&buf), Some((1920, 1080)));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
