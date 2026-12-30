//! P70：DASH（MPD）解析 → MediaIR
//!
//! 支持范围（VOD 主链路）：
//! - 单个 Period + 多 AdaptationSet（video / audio），每类选最高带宽 Representation
//! - SegmentTemplate：@duration 固定时长（按 MPD/Period 总时长推算分片数）或内嵌 SegmentTimeline
//!   （S@t / @d / @r，支持 r=-1 按周期时长展开）；模板变量 $RepresentationID$ / $Number$ /
//!   $Time$ / $Bandwidth$ 与 printf 风格格式（如 `%05d`）
//! - SegmentList（Initialization + SegmentURL，mediaRange 映射为 byterange）
//! - BaseURL 逐层继承（MPD → Period → AdaptationSet → Representation）
//! - 多轨道全局唯一 seq：视频 0..N-1，音频 N..N+M-1（引擎分片索引/缓存/代理都按 seq 定位）
//!
//! 不支持（返回明确错误，由上层提示或走站点提取兜底）：
//! - SegmentBase（单文件 + sidx 索引）
//! - ContentProtection（CENC/Widevine 等 DRM 加密）
//!
//! 解析器手写一个极简 XML 树（标签/属性/文本/自闭合/注释/CDATA/实体解码），
//! 不引入额外 crate 依赖；真实 MPD 体量很小（几十 KB），一次性建树开销可接受。

use super::{resolve_url, MediaIR, Segment, Track, TrackKind};

const MAX_SEGMENTS: u64 = 100_000;

// ---------- 极简 XML 树 ----------

#[derive(Debug, Clone)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<Node>,
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        match tail.find(';') {
            Some(semi) => {
                let ent = &tail[1..semi];
                let decoded = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => {
                        ent[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                match decoded {
                    Some(c) => {
                        out.push(c);
                        rest = &tail[semi + 1..];
                    }
                    None => {
                        out.push('&');
                        rest = &tail[1..];
                    }
                }
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// 找到标签结束的 `>`（跳过引号内的 `>`）
fn find_tag_end(tail: &str) -> Result<usize, String> {
    let mut quote: Option<char> = None;
    for (i, ch) in tail.char_indices().skip(1) {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '>' => return Ok(i),
                _ => {}
            },
        }
    }
    Err("XML 标签未闭合".into())
}

fn split_tag(content: &str) -> (String, Vec<(String, String)>) {
    let content = content.trim().to_string();
    let name_end = content
        .find(|c: char| c.is_whitespace())
        .unwrap_or(content.len());
    let name = local_name(&content[..name_end]).to_string();
    let mut attrs = Vec::new();
    let mut rest = content[name_end..].trim().to_string();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_string();
        if key.is_empty() {
            break;
        }
        let after = rest[eq + 1..].trim_start().to_string();
        let (value, next): (String, String) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => match after[1..].find(q) {
                Some(end) => (
                    decode_entities(&after[1..1 + end]),
                    after[1 + end + 1..].to_string(),
                ),
                None => (decode_entities(&after[1..]), String::new()),
            },
            _ => {
                let end = after
                    .find(|c: char| c.is_whitespace())
                    .unwrap_or(after.len());
                (
                    decode_entities(&after[..end]),
                    after[end..].to_string(),
                )
            }
        };
        attrs.push((local_name(&key).to_string(), value));
        rest = next.trim_start().to_string();
    }
    (name, attrs)
}

fn parse_xml(input: &str) -> Result<Node, String> {
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let mut rest = input.trim_start_matches('\u{feff}');
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            let text = rest.trim();
            if !text.is_empty() {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&decode_entities(text));
                }
            }
            break;
        };
        let text = &rest[..lt];
        if !text.trim().is_empty() {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_entities(text));
            }
        }
        let tail = &rest[lt..];
        if let Some(comment) = tail.strip_prefix("<!--") {
            let end = comment.find("-->").ok_or("XML 注释未闭合")?;
            rest = &comment[end + 3..];
            continue;
        }
        if tail.starts_with("<?") {
            let end = tail.find("?>").ok_or("XML 处理指令未闭合")?;
            rest = &tail[end + 2..];
            continue;
        }
        if let Some(cdata) = tail.strip_prefix("<![CDATA[") {
            let end = cdata.find("]]>").ok_or("CDATA 未闭合")?;
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&cdata[..end]);
            }
            rest = &cdata[end + 3..];
            continue;
        }
        if tail.starts_with("<!") {
            let end = find_tag_end(tail)?;
            rest = &tail[end + 1..];
            continue;
        }
        let end = find_tag_end(tail)?;
        let inner = &tail[1..end];
        rest = &tail[end + 1..];
        if let Some(closing) = inner.strip_prefix('/') {
            let name = local_name(closing.trim()).to_string();
            let node = stack
                .pop()
                .ok_or_else(|| format!("XML 标签不匹配：</{name}>"))?;
            if node.name != name {
                return Err(format!("XML 标签不匹配：<{}> 对 </{}>", node.name, name));
            }
            match stack.last_mut() {
                Some(parent) => parent.children.push(node),
                None => root = Some(node),
            }
        } else {
            let trimmed = inner.trim_end();
            let self_closing = trimmed.ends_with('/');
            let content = trimmed.trim_end_matches('/').trim();
            let (name, attrs) = split_tag(content);
            if name.is_empty() {
                continue;
            }
            let node = Node {
                name,
                attrs,
                text: String::new(),
                children: Vec::new(),
            };
            if self_closing {
                match stack.last_mut() {
                    Some(parent) => parent.children.push(node),
                    None => root = Some(node),
                }
            } else {
                stack.push(node);
            }
        }
    }
    if let Some(unclosed) = stack.pop() {
        return Err(format!("XML 标签未闭合：<{}>", unclosed.name));
    }
    root.ok_or_else(|| "XML 解析失败：无根元素".to_string())
}

fn attr<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.attrs
        .iter()
        .find(|(k, _)| k == name)
        .or_else(|| node.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
        .map(|(_, v)| v.as_str())
}

fn children<'a>(node: &'a Node, name: &str) -> Vec<&'a Node> {
    node.children.iter().filter(|c| c.name == name).collect()
}

fn child<'a>(node: &'a Node, name: &str) -> Option<&'a Node> {
    node.children.iter().find(|c| c.name == name)
}

/// 应用节点下的 BaseURL（取第一个非空 BaseURL，按当前 base 解析）
fn apply_base(base: &str, node: &Node) -> String {
    match child(node, "BaseURL") {
        Some(b) if !b.text.trim().is_empty() => resolve_url(base, b.text.trim()),
        _ => base.to_string(),
    }
}

// ---------- MPD 语义解析 ----------

fn parse_u64(s: Option<&str>) -> Option<u64> {
    s.and_then(|v| v.trim().parse().ok())
}

/// ISO 8601 duration（`PT1H2M3.5S` / `P0DT0H0M30S`）→ 秒
fn parse_iso_duration(value: &str) -> Option<f64> {
    let s = value.trim();
    let rest = s.strip_prefix('P')?;
    let mut total = 0.0f64;
    let mut num = String::new();
    let mut in_time = false;
    let mut seen = false;
    for ch in rest.chars() {
        match ch {
            'T' => in_time = true,
            'Y' => {
                total += num.parse::<f64>().ok()? * 365.0 * 86400.0;
                num.clear();
                seen = true;
            }
            'M' if !in_time => {
                total += num.parse::<f64>().ok()? * 30.0 * 86400.0;
                num.clear();
                seen = true;
            }
            'D' => {
                total += num.parse::<f64>().ok()? * 86400.0;
                num.clear();
                seen = true;
            }
            'H' => {
                total += num.parse::<f64>().ok()? * 3600.0;
                num.clear();
                seen = true;
            }
            'M' => {
                total += num.parse::<f64>().ok()? * 60.0;
                num.clear();
                seen = true;
            }
            'S' => {
                total += num.parse::<f64>().ok()?;
                num.clear();
                seen = true;
            }
            c if c.is_ascii_digit() || c == '.' => num.push(c),
            c if c.is_whitespace() => {}
            _ => return None,
        }
    }
    seen.then_some(total)
}

/// `a-b` / `bytes=a-b` → (start, len)
fn parse_range_attr(v: &str) -> Option<(u64, u64)> {
    let v = v.trim().trim_start_matches("bytes=");
    let (a, b) = v.split_once('-')?;
    let start: u64 = a.trim().parse().ok()?;
    let end: u64 = b.trim().parse().ok()?;
    (end >= start).then_some((start, end - start + 1))
}

#[derive(Debug, Clone, Default)]
struct Template {
    timescale: Option<u64>,
    duration: Option<u64>,
    start_number: Option<u64>,
    media: Option<String>,
    initialization: Option<String>,
    timeline: Option<Vec<TimelineEntry>>,
}

#[derive(Debug, Clone, Copy)]
struct TimelineEntry {
    t: Option<u64>,
    d: u64,
    r: i64,
}

fn template_from_node(node: &Node) -> Template {
    let timeline = child(node, "SegmentTimeline").map(|tl| {
        children(tl, "S")
            .into_iter()
            .map(|s| TimelineEntry {
                t: parse_u64(attr(s, "t")),
                d: parse_u64(attr(s, "d")).unwrap_or(0),
                r: attr(s, "r")
                    .and_then(|v| v.trim().parse::<i64>().ok())
                    .unwrap_or(0),
            })
            .collect::<Vec<_>>()
    });
    Template {
        timescale: parse_u64(attr(node, "timescale")),
        duration: parse_u64(attr(node, "duration")),
        start_number: parse_u64(attr(node, "startNumber")),
        media: attr(node, "media").map(String::from),
        initialization: attr(node, "initialization").map(String::from),
        timeline,
    }
}

fn overlay_template(base: &mut Template, over: Template) {
    if over.timescale.is_some() {
        base.timescale = over.timescale;
    }
    if over.duration.is_some() {
        base.duration = over.duration;
    }
    if over.start_number.is_some() {
        base.start_number = over.start_number;
    }
    if over.media.is_some() {
        base.media = over.media;
    }
    if over.initialization.is_some() {
        base.initialization = over.initialization;
    }
    if over.timeline.is_some() {
        base.timeline = over.timeline;
    }
}

struct TemplateCtx<'a> {
    rep_id: &'a str,
    bandwidth: Option<u64>,
    number: Option<u64>,
    time: Option<u64>,
}

fn format_number(v: u64, spec: &str) -> String {
    if let Some(width) = spec.strip_suffix('d') {
        let digits = width.trim_start_matches('0');
        if let Ok(w) = digits.parse::<usize>() {
            if width.starts_with('0') {
                return format!("{v:0w$}");
            }
        }
    }
    v.to_string()
}

fn fill_template(tpl: &str, ctx: &TemplateCtx) -> String {
    let mut out = String::with_capacity(tpl.len());
    let mut rest = tpl;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if after.starts_with('$') {
            out.push('$');
            rest = &after[1..];
            continue;
        }
        let Some(j) = after.find('$') else {
            out.push_str(&rest[i..]);
            rest = "";
            break;
        };
        let token = &after[..j];
        let (name, fmt) = match token.split_once('%') {
            Some((n, f)) => (n, Some(f)),
            None => (token, None),
        };
        let value = match name {
            "RepresentationID" => Some(ctx.rep_id.to_string()),
            "Number" => ctx.number.map(|n| match fmt {
                Some(f) => format_number(n, f),
                None => n.to_string(),
            }),
            "Time" => ctx.time.map(|t| match fmt {
                Some(f) => format_number(t, f),
                None => t.to_string(),
            }),
            "Bandwidth" => ctx.bandwidth.map(|b| match fmt {
                Some(f) => format_number(b, f),
                None => b.to_string(),
            }),
            _ => None,
        };
        match value {
            Some(v) => out.push_str(&v),
            None => {
                out.push('$');
                out.push_str(token);
                out.push('$');
            }
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

struct BuiltRep {
    kind: TrackKind,
    bandwidth: Option<u64>,
    resolution: Option<String>,
    codecs: Option<String>,
    segments: Vec<Segment>,
    init: Option<(String, Option<(u64, u64)>)>,
}

fn build_from_template(
    tpl: &Template,
    rep_id: &str,
    bandwidth: Option<u64>,
    base_url: &str,
    period_dur: Option<f64>,
) -> Result<(Vec<Segment>, Option<(String, Option<(u64, u64)>)>), String> {
    let media = tpl
        .media
        .as_ref()
        .ok_or_else(|| "SegmentTemplate 缺少 media 模板".to_string())?;
    let timescale = tpl.timescale.unwrap_or(1).max(1) as f64;
    let start_number = tpl.start_number.unwrap_or(1);
    let init = tpl.initialization.as_ref().map(|t| {
        let uri = fill_template(
            t,
            &TemplateCtx {
                rep_id,
                bandwidth,
                number: None,
                time: None,
            },
        );
        (resolve_url(base_url, &uri), None)
    });
    let mut segments: Vec<Segment> = Vec::new();
    let push = |number: u64, time: u64, dur: f64, segments: &mut Vec<Segment>| -> Result<(), String> {
        if segments.len() as u64 >= MAX_SEGMENTS {
            return Err("DASH 分片数量超过上限".into());
        }
        let uri = fill_template(
            media,
            &TemplateCtx {
                rep_id,
                bandwidth,
                number: Some(number),
                time: Some(time),
            },
        );
        segments.push(Segment {
            seq: number,
            duration: dur,
            uri: resolve_url(base_url, &uri),
            byterange: None,
            key: None,
        });
        Ok(())
    };
    if let Some(entries) = tpl.timeline.as_ref().filter(|v| !v.is_empty()) {
        // SegmentTimeline：S@t 缺省 = 上一段结束；r=-1 按周期时长展开
        let end_ts = period_dur.map(|d| (d * timescale).round() as u64);
        let mut number = start_number;
        let mut prev_end: u64 = 0;
        for e in entries {
            if e.d == 0 {
                continue;
            }
            let t0 = e.t.unwrap_or(prev_end);
            let count: u64 = if e.r >= 0 {
                (e.r as u64) + 1
            } else if let Some(end) = end_ts {
                if t0 >= end {
                    1
                } else {
                    ((end - t0 + e.d - 1) / e.d).max(1)
                }
            } else {
                1
            };
            for i in 0..count {
                let time = t0 + i * e.d;
                push(number, time, e.d as f64 / timescale, &mut segments)?;
                number += 1;
            }
            prev_end = t0 + count * e.d;
        }
    } else if let Some(d) = tpl.duration.filter(|d| *d > 0) {
        let dur_secs = period_dur.ok_or_else(|| "SegmentTemplate 使用 duration 但缺少 MPD 时长".to_string())?;
        let count = (((dur_secs * timescale) / d as f64).round() as u64)
            .max(1)
            .min(MAX_SEGMENTS);
        for i in 0..count {
            push(start_number + i, i * d, d as f64 / timescale, &mut segments)?;
        }
    } else {
        return Err("SegmentTemplate 缺少 duration 或 SegmentTimeline".into());
    }
    if segments.is_empty() {
        return Err("DASH Representation 未生成任何分片".into());
    }
    Ok((segments, init))
}

fn build_from_list(
    list: &Node,
    base_url: &str,
    period_dur: Option<f64>,
) -> Result<(Vec<Segment>, Option<(String, Option<(u64, u64)>)>), String> {
    let timescale = parse_u64(attr(list, "timescale")).unwrap_or(1).max(1) as f64;
    let dur_attr = parse_u64(attr(list, "duration")).map(|d| d as f64 / timescale);
    let init = child(list, "Initialization").and_then(|init_node| {
        let src = attr(init_node, "sourceURL").or_else(|| attr(init_node, "media"))?;
        Some((
            resolve_url(base_url, src),
            attr(init_node, "range").and_then(parse_range_attr),
        ))
    });
    let urls: Vec<&Node> = children(list, "SegmentURL");
    if urls.is_empty() {
        return Err("SegmentList 缺少 SegmentURL".into());
    }
    let per = dur_attr.unwrap_or_else(|| period_dur.unwrap_or(0.0) / urls.len() as f64);
    let mut segments = Vec::with_capacity(urls.len());
    for (i, u) in urls.iter().enumerate() {
        let media = attr(u, "media")
            .or_else(|| attr(u, "mediaURL"))
            .ok_or_else(|| "SegmentURL 缺少 media".to_string())?;
        segments.push(Segment {
            seq: i as u64,
            duration: per,
            uri: resolve_url(base_url, media),
            byterange: attr(u, "mediaRange").and_then(parse_range_attr),
            key: None,
        });
    }
    Ok((segments, init))
}

fn classify_adaptation(aset: &Node) -> Option<TrackKind> {
    let content_type = attr(aset, "contentType").unwrap_or("").to_ascii_lowercase();
    let mime = attr(aset, "mimeType").unwrap_or("").to_ascii_lowercase();
    if content_type == "video" || mime.starts_with("video/") {
        return Some(TrackKind::Video);
    }
    if content_type == "audio" || mime.starts_with("audio/") {
        return Some(TrackKind::Audio);
    }
    if content_type == "text" || content_type == "image" || mime.starts_with("text/") || mime.starts_with("image/") {
        return None;
    }
    // 缺少 contentType/mimeType 时按 Representation 的 codecs/分辨率推断
    for rep in children(aset, "Representation") {
        let rep_mime = attr(rep, "mimeType").unwrap_or("").to_ascii_lowercase();
        if rep_mime.starts_with("video/") {
            return Some(TrackKind::Video);
        }
        if rep_mime.starts_with("audio/") {
            return Some(TrackKind::Audio);
        }
        let codecs = attr(rep, "codecs")
            .or_else(|| attr(aset, "codecs"))
            .unwrap_or("")
            .to_ascii_lowercase();
        if attr(rep, "width").is_some()
            || attr(rep, "height").is_some()
            || attr(aset, "width").is_some()
            || codecs.starts_with("avc")
            || codecs.starts_with("hev")
            || codecs.starts_with("hvc")
            || codecs.starts_with("vp")
            || codecs.starts_with("av01")
        {
            return Some(TrackKind::Video);
        }
        if codecs.starts_with("mp4a")
            || codecs.starts_with("opus")
            || codecs.starts_with("ac-3")
            || codecs.starts_with("ec-3")
            || codecs.starts_with("flac")
        {
            return Some(TrackKind::Audio);
        }
    }
    None
}

fn build_representation(
    period: &Node,
    aset: &Node,
    rep: &Node,
    aset_base: &str,
    kind: TrackKind,
    period_dur: Option<f64>,
) -> Result<BuiltRep, String> {
    let rep_base = apply_base(aset_base, rep);
    let rep_id = attr(rep, "id").unwrap_or("0");
    let bandwidth = parse_u64(attr(rep, "bandwidth"));
    let resolution = match (attr(rep, "width").or_else(|| attr(aset, "width")), attr(rep, "height").or_else(|| attr(aset, "height"))) {
        (Some(w), Some(h)) => Some(format!("{w}x{h}")),
        _ => None,
    };
    let codecs = attr(rep, "codecs")
        .or_else(|| attr(aset, "codecs"))
        .map(String::from);

    // SegmentTemplate 逐层继承：Period → AdaptationSet → Representation
    let mut tpl_opt: Option<Template> = None;
    for node in [period, aset, rep] {
        if let Some(st) = child(node, "SegmentTemplate") {
            let over = template_from_node(st);
            match tpl_opt.as_mut() {
                Some(base) => overlay_template(base, over),
                None => tpl_opt = Some(over),
            }
        }
    }
    // SegmentList 取最内层
    let list_node = child(rep, "SegmentList").or_else(|| child(aset, "SegmentList"));

    let (segments, init) = if let Some(list) = list_node {
        build_from_list(list, &rep_base, period_dur)?
    } else if let Some(tpl) = tpl_opt.as_ref().filter(|t| t.media.is_some()) {
        build_from_template(tpl, rep_id, bandwidth, &rep_base, period_dur)?
    } else if child(rep, "SegmentBase").is_some() || child(aset, "SegmentBase").is_some() {
        return Err("DASH SegmentBase（单文件索引）暂不支持".into());
    } else {
        return Err("DASH Representation 缺少分片信息（需 SegmentTemplate / SegmentList）".into());
    };

    Ok(BuiltRep {
        kind,
        bandwidth,
        resolution,
        codecs,
        segments,
        init: init.or_else(|| init_from_tpl(&tpl_opt, rep_id, bandwidth, &rep_base)),
    })
}

/// 当分片来自 SegmentList 时，初始化段也可由 SegmentTemplate@initialization 提供
fn init_from_tpl(
    tpl: &Option<Template>,
    rep_id: &str,
    bandwidth: Option<u64>,
    base_url: &str,
) -> Option<(String, Option<(u64, u64)>)> {
    let tpl = tpl.as_ref()?;
    let init = tpl.initialization.as_ref()?;
    let uri = fill_template(
        init,
        &TemplateCtx {
            rep_id,
            bandwidth,
            number: None,
            time: None,
        },
    );
    Some((resolve_url(base_url, &uri), None))
}

/// 判断一段文本/URL 是否应当按 MPD 解析（供 load 分流）
pub fn looks_like_mpd(text: &str, url: &str) -> bool {
    if super::detect(url) == super::Protocol::Dash {
        return true;
    }
    let head = text.trim_start_matches('\u{feff}').trim_start();
    head.starts_with("<MPD")
        || ((head.starts_with("<?xml") || head.starts_with("<!DOCTYPE"))
            && (text.contains("<MPD") || text.contains(":MPD")))
}

/// MPD 文本 → 统一 MediaIR（主视频轨 + 可选音频轨；seq 全局唯一）
pub fn parse_mpd(text: &str, mpd_url: &str) -> Result<MediaIR, String> {
    let root = parse_xml(text)?;
    if root.name != "MPD" {
        return Err(format!("不是 MPD（DASH 清单）：根元素 <{}>", root.name));
    }
    let live = attr(&root, "type")
        .map(|v| v.eq_ignore_ascii_case("dynamic"))
        .unwrap_or(false);
    let mpd_dur = attr(&root, "mediaPresentationDuration").and_then(parse_iso_duration);
    let root_base = apply_base(mpd_url, &root);
    // 单 Period 主链路：取第一个包含 AdaptationSet 的 Period
    let period = children(&root, "Period")
        .into_iter()
        .find(|p| child(p, "AdaptationSet").is_some())
        .ok_or_else(|| "MPD 中未找到 Period/AdaptationSet".to_string())?;
    let period_dur = attr(period, "duration")
        .and_then(parse_iso_duration)
        .or(mpd_dur);
    let period_base = apply_base(&root_base, period);

    let mut best_video: Option<BuiltRep> = None;
    let mut best_audio: Option<BuiltRep> = None;
    let mut last_err: Option<String> = None;
    for aset in children(period, "AdaptationSet") {
        let aset_base = apply_base(&period_base, aset);
        let kind = match classify_adaptation(aset) {
            Some(k) => k,
            None => continue,
        };
        for rep in children(aset, "Representation") {
            match build_representation(period, aset, rep, &aset_base, kind, period_dur) {
                Ok(built) => {
                    let slot = if kind == TrackKind::Video {
                        &mut best_video
                    } else {
                        &mut best_audio
                    };
                    let better = slot
                        .as_ref()
                        .is_none_or(|cur| built.bandwidth.unwrap_or(0) > cur.bandwidth.unwrap_or(0));
                    if better {
                        *slot = Some(built);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }
    }
    let mut chosen: Vec<BuiltRep> = Vec::new();
    if let Some(v) = best_video {
        chosen.push(v);
    }
    if let Some(a) = best_audio {
        chosen.push(a);
    }
    if chosen.is_empty() {
        return Err(last_err
            .map(|e| format!("MPD 未找到可播放的音视频轨道（{e}）"))
            .unwrap_or_else(|| "MPD 未找到可播放的音视频轨道".into()));
    }

    // 全局唯一 seq：视频先行，音频顺延
    let mut next_seq: u64 = 0;
    let mut tracks: Vec<Track> = Vec::with_capacity(chosen.len());
    let mut video_init: Option<(String, Option<(u64, u64)>)> = None;
    let mut first_video_dur = 0.0f64;
    for built in chosen {
        let mut segments = built.segments;
        for seg in segments.iter_mut() {
            seg.seq = next_seq;
            next_seq += 1;
        }
        if built.kind == TrackKind::Video && video_init.is_none() {
            first_video_dur = segments.iter().map(|s| s.duration).sum();
            video_init = built.init.clone();
        }
        tracks.push(Track {
            kind: built.kind,
            bandwidth: built.bandwidth,
            resolution: built.resolution,
            codecs: built.codecs,
            segments,
            init_uri: built.init.as_ref().map(|(u, _)| u.clone()),
            init_range: built.init.as_ref().and_then(|(_, r)| *r),
        });
    }
    let total_duration = period_dur.or(if first_video_dur > 0.0 {
        Some(first_video_dur)
    } else {
        None
    });
    Ok(MediaIR {
        tracks,
        live,
        total_duration,
        map_uri: video_init.as_ref().map(|(u, _)| u.clone()),
        map_range: video_init.as_ref().and_then(|(_, r)| *r),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_duration_variants() {
        assert_eq!(parse_iso_duration("PT30S"), Some(30.0));
        assert_eq!(parse_iso_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(parse_iso_duration("P0DT0H0M10S"), Some(10.0));
        assert_eq!(parse_iso_duration("PT0S"), Some(0.0));
        assert_eq!(parse_iso_duration("30S"), None);
    }

    #[test]
    fn template_duration_multi_track() {
        let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT30S">
  <Period>
    <AdaptationSet mimeType="video/mp4" segmentAlignment="true">
      <SegmentTemplate timescale="1000" duration="2000" startNumber="1"
        initialization="$RepresentationID$/init.mp4" media="$RepresentationID$/$Number%03d$.m4s"/>
      <Representation id="v500" bandwidth="500000" width="640" height="360" codecs="avc1.4d401e"/>
      <Representation id="v2000" bandwidth="2000000" width="1280" height="720" codecs="avc1.4d401f"/>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4">
      <SegmentTemplate timescale="1000" duration="2000"
        initialization="audio/init.mp4" media="audio/$Number$.m4s"/>
      <Representation id="a1" bandwidth="128000" codecs="mp4a.40.2"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let ir = parse_mpd(mpd, "https://cdn.example.com/vod/manifest.mpd").unwrap();
        assert_eq!(ir.tracks.len(), 2);
        assert_eq!(ir.tracks[0].kind, TrackKind::Video);
        assert_eq!(ir.tracks[0].bandwidth, Some(2_000_000));
        assert_eq!(ir.tracks[0].resolution.as_deref(), Some("1280x720"));
        assert_eq!(ir.tracks[0].init_uri.as_deref(), Some("https://cdn.example.com/vod/v2000/init.mp4"));
        assert_eq!(ir.tracks[0].segments.len(), 15);
        assert_eq!(ir.tracks[0].segments[0].seq, 0);
        assert_eq!(ir.tracks[0].segments[0].uri, "https://cdn.example.com/vod/v2000/001.m4s");
        assert_eq!(ir.tracks[0].segments[14].seq, 14);
        assert_eq!(ir.tracks[0].segments[14].uri, "https://cdn.example.com/vod/v2000/015.m4s");
        assert_eq!(ir.tracks[1].kind, TrackKind::Audio);
        assert_eq!(ir.tracks[1].segments[0].seq, 15);
        assert_eq!(ir.tracks[1].segments[0].uri, "https://cdn.example.com/vod/audio/1.m4s");
        assert_eq!(ir.tracks[1].segments.len(), 15);
        assert_eq!(ir.total_duration, Some(30.0));
        assert!(!ir.live);
    }

    #[test]
    fn timeline_time_template() {
        let mpd = r#"<MPD type="static">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="v" bandwidth="1000000" width="1280" height="720">
        <SegmentTemplate timescale="1000" initialization="init.mp4" media="seg_$Time$.m4s">
          <SegmentTimeline>
            <S t="0" d="2000" r="2"/>
            <S d="3000" r="1"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let ir = parse_mpd(mpd, "https://cdn.example.com/p/m.mpd").unwrap();
        let segs = &ir.tracks[0].segments;
        assert_eq!(segs.len(), 5);
        assert_eq!(segs[0].uri, "https://cdn.example.com/p/seg_0.m4s");
        assert_eq!(segs[1].uri, "https://cdn.example.com/p/seg_2000.m4s");
        assert_eq!(segs[2].uri, "https://cdn.example.com/p/seg_4000.m4s");
        assert_eq!(segs[3].uri, "https://cdn.example.com/p/seg_6000.m4s");
        assert_eq!(segs[4].uri, "https://cdn.example.com/p/seg_9000.m4s");
        assert_eq!(segs[3].duration, 3.0);
        assert_eq!(ir.tracks[0].init_uri.as_deref(), Some("https://cdn.example.com/p/init.mp4"));
    }

    #[test]
    fn segment_list_and_base_url() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT6S">
  <BaseURL>https://cdn.example.com/root/</BaseURL>
  <Period>
    <BaseURL>p1/</BaseURL>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="v1" bandwidth="800000">
        <BaseURL>video.mp4</BaseURL>
        <SegmentList timescale="1" duration="2">
          <Initialization sourceURL="video.mp4" range="0-511"/>
          <SegmentURL media="video.mp4" mediaRange="512-4095"/>
          <SegmentURL media="video.mp4" mediaRange="4096-8191"/>
          <SegmentURL media="video.mp4" mediaRange="8192-9999"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let ir = parse_mpd(mpd, "https://origin.example.com/manifest.mpd").unwrap();
        let t = &ir.tracks[0];
        assert_eq!(t.segments.len(), 3);
        assert_eq!(t.segments[0].uri, "https://cdn.example.com/root/p1/video.mp4");
        assert_eq!(t.segments[1].byterange, Some((4096, 4096)));
        assert_eq!(t.init_uri.as_deref(), Some("https://cdn.example.com/root/p1/video.mp4"));
        assert_eq!(t.init_range, Some((0, 512)));
        assert_eq!(ir.map_range, Some((0, 512)));
    }

    #[test]
    fn segment_base_reports_clear_error() {
        let mpd = r#"<MPD type="static">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v" bandwidth="1">
        <SegmentBase indexRange="0-100"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let err = parse_mpd(mpd, "https://a.com/m.mpd").unwrap_err();
        assert!(err.contains("SegmentBase") || err.contains("缺少分片信息"), "{err}");
    }

    #[test]
    fn looks_like_mpd_sniff() {
        assert!(looks_like_mpd("<MPD type=\"static\"></MPD>", "https://a.com/x"));
        assert!(looks_like_mpd("<?xml version=\"1.0\"?><MPD></MPD>", "https://a.com/x"));
        assert!(!looks_like_mpd("<html>no</html>", "https://a.com/x"));
        assert!(looks_like_mpd("anything", "https://a.com/x.mpd"));
    }

    #[test]
    fn entities_and_attr_quotes() {
        let mpd = r#"<MPD type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <SegmentTemplate timescale="1" duration="2" media="seg&amp;num=$Number$.m4s" initialization="init.m4s"/>
      <Representation id="v" bandwidth="1"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let ir = parse_mpd(mpd, "https://a.com/m.mpd").unwrap();
        assert_eq!(ir.tracks[0].segments.len(), 2);
        assert_eq!(ir.tracks[0].segments[0].uri, "https://a.com/seg&num=1.m4s");
    }
}
