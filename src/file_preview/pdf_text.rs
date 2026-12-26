use super::office::{PageTextLayer, TextSpan};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use std::{collections::HashMap, io::Read};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ObjId(u32, u16);

#[derive(Clone, Debug)]
enum PdfObj {
    Null,
    Bool,
    Int(i64),
    Real(f64),
    Name(String),
    Str,
    Array(Vec<PdfObj>),
    Dict(HashMap<String, PdfObj>),
    Stream(HashMap<String, PdfObj>, Vec<u8>),
    Ref(ObjId),
}

impl PdfObj {
    fn as_dict(&self) -> Option<&HashMap<String, PdfObj>> {
        match self {
            Self::Dict(d) | Self::Stream(d, _) => Some(d),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[PdfObj]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(n) => Some(n.as_str()),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Real(r) => Some(*r),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }

    fn as_ref(&self) -> Option<ObjId> {
        match self {
            Self::Ref(id) => Some(*id),
            _ => None,
        }
    }
}

type PageEntry = (ObjId, [f64; 4], Option<HashMap<String, PdfObj>>);

struct PdfDoc {
    objects: HashMap<ObjId, PdfObj>,
}

impl PdfDoc {
    fn parse(bytes: &[u8]) -> Self {
        let mut objects = HashMap::new();
        let mut pos = 0usize;
        let len = bytes.len();
        while pos < len {
            skip_ws_and_comments(bytes, &mut pos);
            if pos >= len {
                break;
            }
            if bytes[pos..].starts_with(b"xref")
                || bytes[pos..].starts_with(b"trailer")
                || bytes[pos..].starts_with(b"startxref")
                || bytes[pos..].starts_with(b"%%EOF")
            {
                // Advance past line in case of incremental updates.
                while pos < len && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                    pos += 1;
                }
                continue;
            }
            let saved = pos;
            if let Some((num, gen_num)) = try_parse_obj_header(bytes, &mut pos) {
                let mut val = parse_value(bytes, &mut pos).unwrap_or(PdfObj::Null);
                skip_ws_and_comments(bytes, &mut pos);
                if bytes[pos..].starts_with(b"stream")
                    && let PdfObj::Dict(dict) = val
                {
                    pos += 6;
                    if pos < len && bytes[pos] == b'\r' {
                        pos += 1;
                    }
                    if pos < len && bytes[pos] == b'\n' {
                        pos += 1;
                    }
                    let stream_start = pos;
                    let explicit_len = dict
                        .get("Length")
                        .and_then(PdfObj::as_i64)
                        .and_then(|n| usize::try_from(n).ok());
                    let data = if let Some(slen) = explicit_len
                        && stream_start.saturating_add(slen) <= len
                    {
                        pos = stream_start + slen;
                        bytes[stream_start..pos].to_vec()
                    } else if let Some(rel_end) =
                        find_subslice(&bytes[stream_start..], b"endstream")
                    {
                        let mut end = stream_start + rel_end;
                        if end > stream_start && bytes[end - 1] == b'\n' {
                            end -= 1;
                            if end > stream_start && bytes[end - 1] == b'\r' {
                                end -= 1;
                            }
                        }
                        pos = stream_start + rel_end;
                        bytes[stream_start..end].to_vec()
                    } else {
                        pos = len;
                        Vec::new()
                    };
                    skip_ws_and_comments(bytes, &mut pos);
                    if bytes[pos..].starts_with(b"endstream") {
                        pos += 9;
                    }
                    val = PdfObj::Stream(dict, data);
                }
                skip_ws_and_comments(bytes, &mut pos);
                if bytes[pos..].starts_with(b"endobj") {
                    pos += 6;
                }
                objects.insert(ObjId(num, gen_num), val);
            } else {
                // Skip unrecognized token/line safely.
                pos = saved + 1;
                while pos < len && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                    pos += 1;
                }
            }
        }
        Self { objects }
    }

    fn resolve<'a>(&'a self, obj: &'a PdfObj) -> Option<&'a PdfObj> {
        let mut cur = obj;
        for _ in 0..8 {
            match cur {
                PdfObj::Ref(id) => cur = self.objects.get(id)?,
                other => return Some(other),
            }
        }
        None
    }

    fn resolve_id(&self, id: ObjId) -> Option<&PdfObj> {
        self.objects.get(&id).and_then(|o| self.resolve(o))
    }

    fn stream_bytes(&self, obj: &PdfObj) -> Option<Vec<u8>> {
        let PdfObj::Stream(dict, raw) = self.resolve(obj)? else {
            return None;
        };
        let is_flate = match dict.get("Filter").and_then(|f| self.resolve(f)) {
            Some(PdfObj::Name(name)) => name == "FlateDecode",
            Some(PdfObj::Array(items)) => items
                .iter()
                .filter_map(|i| self.resolve(i).and_then(PdfObj::as_name))
                .any(|name| name == "FlateDecode"),
            _ => false,
        };
        if !is_flate {
            return Some(raw.clone());
        }
        let mut out = Vec::new();
        if ZlibDecoder::new(raw.as_slice())
            .read_to_end(&mut out)
            .is_ok()
        {
            return Some(out);
        }
        out.clear();
        DeflateDecoder::new(raw.as_slice())
            .read_to_end(&mut out)
            .ok()
            .map(|_| out)
    }

    fn page_ids(&self) -> Vec<PageEntry> {
        let catalog = self.objects.values().find(|obj| {
            obj.as_dict()
                .and_then(|d| d.get("Type"))
                .and_then(|t| self.resolve(t))
                .and_then(PdfObj::as_name)
                == Some("Catalog")
        });
        let Some(pages_ref) = catalog
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("Pages"))
            .and_then(PdfObj::as_ref)
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        self.collect_pages(pages_ref, None, None, &mut out, 0);
        out
    }

    fn collect_pages(
        &self,
        id: ObjId,
        inherited_box: Option<[f64; 4]>,
        inherited_res: Option<HashMap<String, PdfObj>>,
        out: &mut Vec<PageEntry>,
        depth: usize,
    ) {
        if depth > 32 {
            return;
        }
        let Some(dict) = self.resolve_id(id).and_then(PdfObj::as_dict) else {
            return;
        };
        let media_box = dict
            .get("MediaBox")
            .and_then(|b| self.parse_rect(b))
            .or(inherited_box);
        let resources = dict
            .get("Resources")
            .and_then(|r| self.resolve(r))
            .and_then(PdfObj::as_dict)
            .cloned()
            .or(inherited_res);
        let typ = dict
            .get("Type")
            .and_then(|t| self.resolve(t))
            .and_then(PdfObj::as_name);
        if typ == Some("Pages")
            && let Some(kids) = dict
                .get("Kids")
                .and_then(|k| self.resolve(k))
                .and_then(PdfObj::as_array)
        {
            for kid in kids {
                if let Some(kid_id) = kid.as_ref() {
                    self.collect_pages(kid_id, media_box, resources.clone(), out, depth + 1);
                }
            }
        } else if typ == Some("Page") {
            let mb = media_box.unwrap_or([0.0, 0.0, 612.0, 792.0]);
            out.push((id, mb, resources));
        }
    }

    fn parse_rect(&self, obj: &PdfObj) -> Option<[f64; 4]> {
        let arr = self.resolve(obj)?.as_array()?;
        if arr.len() < 4 {
            return None;
        }
        Some([
            self.resolve(&arr[0])?.as_f64()?,
            self.resolve(&arr[1])?.as_f64()?,
            self.resolve(&arr[2])?.as_f64()?,
            self.resolve(&arr[3])?.as_f64()?,
        ])
    }

    fn parse_matrix(&self, obj: &PdfObj) -> Option<[f64; 6]> {
        let arr = self.resolve(obj)?.as_array()?;
        if arr.len() < 6 {
            return None;
        }
        Some([
            self.resolve(&arr[0])?.as_f64()?,
            self.resolve(&arr[1])?.as_f64()?,
            self.resolve(&arr[2])?.as_f64()?,
            self.resolve(&arr[3])?.as_f64()?,
            self.resolve(&arr[4])?.as_f64()?,
            self.resolve(&arr[5])?.as_f64()?,
        ])
    }

    fn load_font(&self, obj: &PdfObj) -> FontInfo {
        let Some(dict) = self.resolve(obj).and_then(PdfObj::as_dict) else {
            return FontInfo::default();
        };
        let subtype = dict
            .get("Subtype")
            .and_then(|s| self.resolve(s))
            .and_then(PdfObj::as_name);
        let two_byte = subtype == Some("Type0");
        let to_unicode = dict
            .get("ToUnicode")
            .and_then(|u| self.stream_bytes(u))
            .map(|bytes| parse_to_unicode_cmap(&bytes))
            .unwrap_or_default();

        let mut default_width = 1000.0f64;
        let mut widths = HashMap::new();
        let mut ascent = 800.0f64;
        let mut descent = -200.0f64;

        if two_byte {
            if let Some(desc) = dict
                .get("DescendantFonts")
                .and_then(|d| self.resolve(d))
                .and_then(PdfObj::as_array)
                .and_then(|arr| arr.first())
                .and_then(|f| self.resolve(f))
                .and_then(PdfObj::as_dict)
            {
                if let Some(dw) = desc
                    .get("DW")
                    .and_then(|v| self.resolve(v))
                    .and_then(PdfObj::as_f64)
                {
                    default_width = dw;
                }
                if let Some(w_arr) = desc
                    .get("W")
                    .and_then(|v| self.resolve(v))
                    .and_then(PdfObj::as_array)
                {
                    parse_cid_widths(self, w_arr, &mut widths);
                }
                if let Some(fd) = desc
                    .get("FontDescriptor")
                    .and_then(|v| self.resolve(v))
                    .and_then(PdfObj::as_dict)
                {
                    read_font_descriptor(self, fd, &mut ascent, &mut descent);
                }
            }
        } else {
            default_width = 500.0;
            if let Some(first) = dict
                .get("FirstChar")
                .and_then(|v| self.resolve(v))
                .and_then(PdfObj::as_i64)
                && let Some(w_arr) = dict
                    .get("Widths")
                    .and_then(|v| self.resolve(v))
                    .and_then(PdfObj::as_array)
            {
                for (i, item) in w_arr.iter().enumerate() {
                    if let Some(w) = self.resolve(item).and_then(PdfObj::as_f64)
                        && let Ok(code) = u16::try_from(first + i as i64)
                    {
                        widths.insert(code, w);
                    }
                }
            }
            if let Some(fd) = dict
                .get("FontDescriptor")
                .and_then(|v| self.resolve(v))
                .and_then(PdfObj::as_dict)
            {
                read_font_descriptor(self, fd, &mut ascent, &mut descent);
            }
        }

        FontInfo {
            two_byte,
            to_unicode,
            widths,
            default_width,
            ascent,
            descent,
        }
    }
}

fn read_font_descriptor(
    doc: &PdfDoc,
    fd: &HashMap<String, PdfObj>,
    ascent: &mut f64,
    descent: &mut f64,
) {
    if let Some(a) = fd
        .get("Ascent")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64)
        && a > 100.0
        && a <= 1500.0
    {
        *ascent = a;
    }
    if let Some(d) = fd
        .get("Descent")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64)
        && (-800.0..-10.0).contains(&d)
    {
        *descent = d;
    }
}

fn parse_cid_widths(doc: &PdfDoc, arr: &[PdfObj], out: &mut HashMap<u16, f64>) {
    let mut i = 0usize;
    while i + 1 < arr.len() {
        let Some(first) = doc.resolve(&arr[i]).and_then(PdfObj::as_i64) else {
            i += 1;
            continue;
        };
        match doc.resolve(&arr[i + 1]) {
            Some(PdfObj::Array(items)) => {
                for (offset, item) in items.iter().enumerate() {
                    if let Some(w) = doc.resolve(item).and_then(PdfObj::as_f64)
                        && let Ok(cid) = u16::try_from(first + offset as i64)
                    {
                        out.insert(cid, w);
                    }
                }
                i += 2;
            }
            Some(second) => {
                if i + 2 < arr.len()
                    && let Some(last) = second.as_i64()
                    && let Some(w) = doc.resolve(&arr[i + 2]).and_then(PdfObj::as_f64)
                {
                    let lo = first.max(0) as u32;
                    let hi = last.min(u16::MAX as i64).max(0) as u32;
                    for cid in lo..=hi {
                        out.insert(cid as u16, w);
                    }
                    i += 3;
                } else {
                    i += 2;
                }
            }
            None => i += 2,
        }
    }
}

#[derive(Clone, Debug)]
struct FontInfo {
    two_byte: bool,
    to_unicode: HashMap<u16, String>,
    widths: HashMap<u16, f64>,
    default_width: f64,
    ascent: f64,
    descent: f64,
}

impl Default for FontInfo {
    fn default() -> Self {
        Self {
            two_byte: false,
            to_unicode: HashMap::new(),
            widths: HashMap::new(),
            default_width: 500.0,
            ascent: 800.0,
            descent: -200.0,
        }
    }
}

impl FontInfo {
    fn width(&self, code: u16) -> f64 {
        self.widths
            .get(&code)
            .copied()
            .unwrap_or(self.default_width)
    }

    fn decode_code(&self, code: u16) -> Option<String> {
        if let Some(s) = self.to_unicode.get(&code) {
            return Some(s.clone());
        }
        if !self.two_byte && (0x20..=0x7e).contains(&code) {
            return Some((code as u8 as char).to_string());
        }
        None
    }
}

fn parse_to_unicode_cmap(bytes: &[u8]) -> HashMap<u16, String> {
    let mut map = HashMap::new();
    let tokens = tokenize_content(bytes);
    let mut i = 0usize;
    while i < tokens.len() {
        match &tokens[i] {
            ContentToken::Op(op) if op == "beginbfchar" => {
                i += 1;
                while i < tokens.len() {
                    if matches!(&tokens[i], ContentToken::Op(op) if op == "endbfchar") {
                        i += 1;
                        break;
                    }
                    if i + 1 < tokens.len()
                        && let (ContentToken::Str(src), ContentToken::Str(dst)) =
                            (&tokens[i], &tokens[i + 1])
                    {
                        if let Some(code) = bytes_to_u16(src) {
                            let decoded = decode_utf16be(dst);
                            if !decoded.is_empty() {
                                map.insert(code, decoded);
                            }
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            ContentToken::Op(op) if op == "beginbfrange" => {
                i += 1;
                while i < tokens.len() {
                    if matches!(&tokens[i], ContentToken::Op(op) if op == "endbfrange") {
                        i += 1;
                        break;
                    }
                    if i + 2 < tokens.len()
                        && let (ContentToken::Str(lo_b), ContentToken::Str(hi_b)) =
                            (&tokens[i], &tokens[i + 1])
                    {
                        let (lo, hi) = (bytes_to_u16(lo_b), bytes_to_u16(hi_b));
                        match &tokens[i + 2] {
                            ContentToken::Str(dst) => {
                                if let (Some(lo), Some(hi)) = (lo, hi) {
                                    let base = decode_utf16be(dst);
                                    if let Some(first_ch) = base.chars().next()
                                        && base.chars().count() == 1
                                    {
                                        let base_cp = first_ch as u32;
                                        for c in lo..=hi {
                                            if let Some(ch) =
                                                char::from_u32(base_cp + u32::from(c - lo))
                                            {
                                                map.insert(c, ch.to_string());
                                            }
                                        }
                                    } else if !base.is_empty() {
                                        map.insert(lo, base);
                                    }
                                }
                            }
                            ContentToken::Array(arr) => {
                                if let Some(lo) = lo {
                                    for (idx, item) in arr.iter().enumerate() {
                                        if let ContentToken::Str(dst) = item
                                            && let Ok(code) =
                                                u16::try_from(u32::from(lo) + idx as u32)
                                        {
                                            let decoded = decode_utf16be(dst);
                                            if !decoded.is_empty() {
                                                map.insert(code, decoded);
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        i += 3;
                    } else {
                        i += 1;
                    }
                }
            }
            _ => i += 1,
        }
    }
    map
}

fn bytes_to_u16(bytes: &[u8]) -> Option<u16> {
    match bytes.len() {
        1 => Some(u16::from(bytes[0])),
        2 => Some(u16::from_be_bytes([bytes[0], bytes[1]])),
        _ => None,
    }
}

fn decode_utf16be(bytes: &[u8]) -> String {
    let slice = if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        &bytes[2..]
    } else {
        bytes
    };
    if slice.len() == 1 {
        return (slice[0] as char).to_string();
    }
    let units = slice
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes);
    char::decode_utf16(units)
        .filter_map(Result::ok)
        .filter(|&c| c != '\u{0000}' && c != '\u{FEFF}' && c != '\u{00AD}' && c != '\u{FFFC}')
        .collect()
}

fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        decode_utf16be(bytes)
    } else {
        String::from_utf8_lossy(bytes)
            .chars()
            .filter(|&c| c != '\u{0000}' && c != '\u{FEFF}' && c != '\u{00AD}' && c != '\u{FFFC}')
            .collect()
    }
}

#[derive(Clone, Debug)]
struct RawPiece {
    text: String,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

#[derive(Clone, Debug)]
struct ActualTextFrame {
    text: String,
    bbox: Option<(f32, f32, f32, f32)>,
}

struct PageExtractor<'a> {
    doc: &'a PdfDoc,
    mb_x0: f64,
    mb_y0: f64,
    mb_w: f64,
    mb_h: f64,
    font_cache: HashMap<ObjId, FontInfo>,
    pieces: Vec<RawPiece>,
}

impl<'a> PageExtractor<'a> {
    fn new(doc: &'a PdfDoc, media_box: [f64; 4]) -> Self {
        let mb_x0 = media_box[0].min(media_box[2]);
        let mb_y0 = media_box[1].min(media_box[3]);
        let mb_w = (media_box[2] - media_box[0]).abs().max(1.0);
        let mb_h = (media_box[3] - media_box[1]).abs().max(1.0);
        Self {
            doc,
            mb_x0,
            mb_y0,
            mb_w,
            mb_h,
            font_cache: HashMap::new(),
            pieces: Vec::new(),
        }
    }

    fn load_resource_fonts(
        &mut self,
        resources: Option<&HashMap<String, PdfObj>>,
    ) -> HashMap<String, FontInfo> {
        let mut fonts = HashMap::new();
        let Some(font_dict) = resources
            .and_then(|r| r.get("Font"))
            .and_then(|f| self.doc.resolve(f))
            .and_then(PdfObj::as_dict)
        else {
            return fonts;
        };
        for (name, val) in font_dict {
            let info = if let Some(id) = val.as_ref() {
                self.font_cache
                    .entry(id)
                    .or_insert_with(|| self.doc.load_font(val))
                    .clone()
            } else {
                self.doc.load_font(val)
            };
            fonts.insert(name.clone(), info);
        }
        fonts
    }

    fn execute_stream(
        &mut self,
        stream_bytes: &[u8],
        resources: Option<&HashMap<String, PdfObj>>,
        initial_ctm: [f64; 6],
        depth: usize,
    ) {
        if depth > 12 {
            return;
        }
        let fonts = self.load_resource_fonts(resources);
        let default_font = FontInfo::default();
        let tokens = tokenize_content(stream_bytes);
        let mut operands: Vec<ContentToken> = Vec::new();
        let mut ctm = initial_ctm;
        let mut ctm_stack: Vec<[f64; 6]> = Vec::new();
        let mut tm = IDENTITY;
        let mut tlm = IDENTITY;
        let mut font_name: Option<String> = None;
        let mut font_size = 12.0f64;
        let mut tc = 0.0f64;
        let mut tw = 0.0f64;
        let mut tz = 1.0f64;
        let mut tl = 0.0f64;
        let mut actual_stack: Vec<Option<ActualTextFrame>> = Vec::new();

        for token in tokens {
            let ContentToken::Op(op) = token else {
                operands.push(token);
                continue;
            };
            match op.as_str() {
                "q" => ctm_stack.push(ctm),
                "Q" => {
                    if let Some(prev) = ctm_stack.pop() {
                        ctm = prev;
                    }
                }
                "cm" => {
                    if let Some(m) = pop_matrix(&operands) {
                        ctm = mul_mat(m, ctm);
                    }
                }
                "BT" => {
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                "ET" => {
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                "Tf" => {
                    if operands.len() >= 2
                        && let (ContentToken::Name(name), Some(sz)) = (
                            &operands[operands.len() - 2],
                            operands[operands.len() - 1].as_f64(),
                        )
                    {
                        font_name = Some(name.clone());
                        font_size = sz.abs().max(0.1);
                    }
                }
                "Tc" => {
                    if let Some(v) = operands.last().and_then(ContentToken::as_f64) {
                        tc = v;
                    }
                }
                "Tw" => {
                    if let Some(v) = operands.last().and_then(ContentToken::as_f64) {
                        tw = v;
                    }
                }
                "Tz" => {
                    if let Some(v) = operands.last().and_then(ContentToken::as_f64)
                        && v > 0.0
                    {
                        tz = v / 100.0;
                    }
                }
                "TL" => {
                    if let Some(v) = operands.last().and_then(ContentToken::as_f64) {
                        tl = v;
                    }
                }
                "Tm" => {
                    if let Some(m) = pop_matrix(&operands) {
                        tm = m;
                        tlm = m;
                    }
                }
                "Td" => {
                    if let Some((tx, ty)) = pop_pair(&operands) {
                        tlm = mul_mat([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                        tm = tlm;
                    }
                }
                "TD" => {
                    if let Some((tx, ty)) = pop_pair(&operands) {
                        tl = -ty;
                        tlm = mul_mat([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                        tm = tlm;
                    }
                }
                "T*" => {
                    tlm = mul_mat([1.0, 0.0, 0.0, 1.0, 0.0, -tl], tlm);
                    tm = tlm;
                }
                "BMC" => actual_stack.push(None),
                "BDC" => {
                    let frame = operands
                        .last()
                        .and_then(|t| match t {
                            ContentToken::Dict(d) => d.get("ActualText"),
                            _ => None,
                        })
                        .and_then(|v| match v {
                            ContentToken::Str(b) => Some(decode_pdf_text_string(b)),
                            _ => None,
                        })
                        .map(|text| ActualTextFrame { text, bbox: None });
                    actual_stack.push(frame);
                }
                "EMC" => {
                    if let Some(Some(frame)) = actual_stack.pop()
                        && let Some((l, t, r, b)) = frame.bbox
                        && !frame.text.is_empty()
                    {
                        if let Some(parent) = actual_stack.iter_mut().rev().find_map(Option::as_mut)
                        {
                            expand_bbox(&mut parent.bbox, (l, t, r, b));
                        } else {
                            self.pieces.push(RawPiece {
                                text: frame.text,
                                left: l,
                                top: t,
                                right: r,
                                bottom: b,
                            });
                        }
                    }
                }
                "Tj" => {
                    if let Some(ContentToken::Str(bytes)) = operands.last() {
                        let font = font_name
                            .as_deref()
                            .and_then(|n| fonts.get(n))
                            .unwrap_or(&default_font);
                        self.emit_string_bytes(
                            bytes,
                            font,
                            font_size,
                            tc,
                            tw,
                            tz,
                            &mut tm,
                            ctm,
                            &mut actual_stack,
                        );
                    }
                }
                "'" => {
                    tlm = mul_mat([1.0, 0.0, 0.0, 1.0, 0.0, -tl], tlm);
                    tm = tlm;
                    if let Some(ContentToken::Str(bytes)) = operands.last() {
                        let font = font_name
                            .as_deref()
                            .and_then(|n| fonts.get(n))
                            .unwrap_or(&default_font);
                        self.emit_string_bytes(
                            bytes,
                            font,
                            font_size,
                            tc,
                            tw,
                            tz,
                            &mut tm,
                            ctm,
                            &mut actual_stack,
                        );
                    }
                }
                "\"" => {
                    if operands.len() >= 3
                        && let (Some(aw), Some(ac), ContentToken::Str(bytes)) = (
                            operands[operands.len() - 3].as_f64(),
                            operands[operands.len() - 2].as_f64(),
                            &operands[operands.len() - 1],
                        )
                    {
                        tw = aw;
                        tc = ac;
                        tlm = mul_mat([1.0, 0.0, 0.0, 1.0, 0.0, -tl], tlm);
                        tm = tlm;
                        let font = font_name
                            .as_deref()
                            .and_then(|n| fonts.get(n))
                            .unwrap_or(&default_font);
                        self.emit_string_bytes(
                            bytes,
                            font,
                            font_size,
                            tc,
                            tw,
                            tz,
                            &mut tm,
                            ctm,
                            &mut actual_stack,
                        );
                    }
                }
                "TJ" => {
                    if let Some(ContentToken::Array(items)) = operands.last() {
                        let font = font_name
                            .as_deref()
                            .and_then(|n| fonts.get(n))
                            .unwrap_or(&default_font);
                        for item in items {
                            match item {
                                ContentToken::Str(bytes) => {
                                    self.emit_string_bytes(
                                        bytes,
                                        font,
                                        font_size,
                                        tc,
                                        tw,
                                        tz,
                                        &mut tm,
                                        ctm,
                                        &mut actual_stack,
                                    );
                                }
                                ContentToken::Num(adj) => {
                                    let dx = -adj / 1000.0 * font_size * tz;
                                    tm = mul_mat([1.0, 0.0, 0.0, 1.0, dx, 0.0], tm);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "Do" => {
                    if let Some(ContentToken::Name(name)) = operands.last()
                        && let Some(xobj_ref) = resources
                            .and_then(|r| r.get("XObject"))
                            .and_then(|x| self.doc.resolve(x))
                            .and_then(PdfObj::as_dict)
                            .and_then(|d| d.get(name))
                        && let Some(xobj) = self.doc.resolve(xobj_ref)
                        && let Some(xdict) = xobj.as_dict()
                        && xdict
                            .get("Subtype")
                            .and_then(|s| self.doc.resolve(s))
                            .and_then(PdfObj::as_name)
                            == Some("Form")
                        && let Some(form_bytes) = self.doc.stream_bytes(xobj)
                    {
                        let form_mat = xdict
                            .get("Matrix")
                            .and_then(|m| self.doc.parse_matrix(m))
                            .unwrap_or(IDENTITY);
                        let form_res = xdict
                            .get("Resources")
                            .and_then(|r| self.doc.resolve(r))
                            .and_then(PdfObj::as_dict)
                            .or(resources);
                        self.execute_stream(
                            &form_bytes,
                            form_res,
                            mul_mat(form_mat, ctm),
                            depth + 1,
                        );
                    }
                }
                _ => {}
            }
            operands.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_string_bytes(
        &mut self,
        bytes: &[u8],
        font: &FontInfo,
        font_size: f64,
        tc: f64,
        tw: f64,
        tz: f64,
        tm: &mut [f64; 6],
        ctm: [f64; 6],
        actual_stack: &mut [Option<ActualTextFrame>],
    ) {
        let asc = font_size * font.ascent / 1000.0;
        let desc = font_size * font.descent / 1000.0;
        let active_actual = actual_stack.iter().any(Option::is_some);

        let codes: Vec<u16> = if font.two_byte {
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_be_bytes)
                .collect()
        } else {
            bytes.iter().map(|&b| u16::from(b)).collect()
        };

        for code in codes {
            let w = font.width(code);
            let is_space = !font.two_byte && code == 0x20;
            let adv = (w / 1000.0 * font_size + tc + if is_space { tw } else { 0.0 }) * tz;
            let total = mul_mat(*tm, ctm);
            let bbox = self.glyph_norm_bbox(total, adv.max(font_size * 0.1), asc, desc);
            *tm = mul_mat([1.0, 0.0, 0.0, 1.0, adv, 0.0], *tm);

            let Some(bbox) = bbox else {
                continue;
            };
            if active_actual {
                if let Some(frame) = actual_stack.iter_mut().rev().find_map(Option::as_mut) {
                    expand_bbox(&mut frame.bbox, bbox);
                }
            } else if let Some(text) = font.decode_code(code)
                && !text.is_empty()
            {
                self.pieces.push(RawPiece {
                    text,
                    left: bbox.0,
                    top: bbox.1,
                    right: bbox.2,
                    bottom: bbox.3,
                });
            }
        }
    }

    fn glyph_norm_bbox(
        &self,
        mat: [f64; 6],
        adv: f64,
        asc: f64,
        desc: f64,
    ) -> Option<(f32, f32, f32, f32)> {
        let corners = [
            apply_mat(mat, 0.0, desc),
            apply_mat(mat, adv, desc),
            apply_mat(mat, adv, asc),
            apply_mat(mat, 0.0, asc),
        ];
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (px, py) in corners {
            let nx = (px - self.mb_x0) / self.mb_w;
            let ny = 1.0 - (py - self.mb_y0) / self.mb_h;
            min_x = min_x.min(nx);
            max_x = max_x.max(nx);
            min_y = min_y.min(ny);
            max_y = max_y.max(ny);
        }
        let l = (min_x as f32).clamp(0.0, 1.0);
        let t = (min_y as f32).clamp(0.0, 1.0);
        let r = (max_x as f32).clamp(0.0, 1.0);
        let b = (max_y as f32).clamp(0.0, 1.0);
        (r > l && b > t).then_some((l, t, r, b))
    }

    fn finish(self) -> PageTextLayer {
        if self.pieces.is_empty() {
            return PageTextLayer::default();
        }
        let aspect = (self.mb_h / self.mb_w).max(0.1) as f32;
        #[derive(Clone)]
        struct TaggedSpan {
            span: TextSpan,
            leading_ws: bool,
            trailing_ws: bool,
            ws_only: bool,
        }
        let mut tagged_by_idx: Vec<TaggedSpan> = Vec::with_capacity(self.pieces.len());
        for p in self.pieces {
            let leading_ws = p.text.chars().next().is_some_and(char::is_whitespace);
            let trailing_ws = p.text.chars().last().is_some_and(char::is_whitespace);
            let trimmed = p.text.trim();
            let ws_only = trimmed.is_empty();
            tagged_by_idx.push(TaggedSpan {
                span: TextSpan {
                    text: trimmed.to_owned(),
                    left: p.left,
                    top: p.top,
                    right: p.right,
                    bottom: p.bottom,
                    break_after: "",
                },
                leading_ws,
                trailing_ws,
                ws_only,
            });
        }
        if tagged_by_idx.iter().all(|t| t.ws_only) {
            return PageTextLayer::default();
        }
        // Build index-preserving sorted lines using vertical midpoint bands.
        let mut order: Vec<usize> = (0..tagged_by_idx.len()).collect();
        order.sort_by(|&ia, &ib| {
            let a = &tagged_by_idx[ia].span;
            let b = &tagged_by_idx[ib].span;
            let ca = (a.top + a.bottom) * 0.5;
            let cb = (b.top + b.bottom) * 0.5;
            ca.total_cmp(&cb).then_with(|| a.left.total_cmp(&b.left))
        });
        let mut bands: Vec<(f32, f32, Vec<usize>)> = Vec::new();
        for idx in order {
            let s = &tagged_by_idx[idx].span;
            let cy = (s.top + s.bottom) * 0.5;
            let h = (s.bottom - s.top).max(0.002);
            if let Some((bt, bb, items)) = bands.last_mut() {
                let bh = (*bb - *bt).max(0.002);
                let bcy = (*bt + *bb) * 0.5;
                let overlap = bb.min(s.bottom) - bt.max(s.top);
                let min_h = bh.min(h);
                if overlap >= min_h * 0.35 || (cy - bcy).abs() <= min_h * 0.45 {
                    *bt = bt.min(s.top);
                    *bb = bb.max(s.bottom);
                    items.push(idx);
                    continue;
                }
            }
            bands.push((s.top, s.bottom, vec![idx]));
        }
        let mut spans = Vec::new();
        for (_, _, mut line_indices) in bands {
            line_indices.sort_by(|&ia, &ib| {
                tagged_by_idx[ia]
                    .span
                    .left
                    .total_cmp(&tagged_by_idx[ib].span.left)
            });
            let mut merged: Vec<TaggedSpan> = Vec::new();
            let mut saw_space_sep = false;
            for idx in line_indices {
                let piece = tagged_by_idx[idx].clone();
                if piece.ws_only {
                    if !merged.is_empty() {
                        saw_space_sep = true;
                    }
                    continue;
                }
                if let Some(prev) = merged.last_mut() {
                    let h_y = (prev.span.bottom - prev.span.top)
                        .max(piece.span.bottom - piece.span.top)
                        .max(0.004);
                    let h_x = h_y * aspect;
                    let gap = piece.span.left - prev.span.right;
                    let explicit_ws = saw_space_sep || prev.trailing_ws || piece.leading_ws;
                    if !explicit_ws && gap <= h_x * 0.18 && gap >= -h_x * 0.5 {
                        prev.span.text.push_str(&piece.span.text);
                        prev.span.left = prev.span.left.min(piece.span.left);
                        prev.span.top = prev.span.top.min(piece.span.top);
                        prev.span.right = prev.span.right.max(piece.span.right);
                        prev.span.bottom = prev.span.bottom.max(piece.span.bottom);
                        prev.trailing_ws = piece.trailing_ws;
                        saw_space_sep = false;
                        continue;
                    }
                    prev.span.break_after = if gap > h_x * 1.4 { "\t" } else { " " };
                }
                saw_space_sep = false;
                merged.push(piece);
            }
            if let Some(last) = merged.last_mut() {
                last.span.break_after = "\n";
            }
            spans.extend(merged.into_iter().map(|t| t.span));
        }
        PageTextLayer { spans }
    }
}

pub(super) fn extract_pdf_text_layers(pdf_bytes: &[u8]) -> Vec<PageTextLayer> {
    let doc = PdfDoc::parse(pdf_bytes);
    let pages = doc.page_ids();
    pages
        .into_iter()
        .map(|(page_id, media_box, resources)| {
            let mut extractor = PageExtractor::new(&doc, media_box);
            let Some(page_dict) = doc.resolve_id(page_id).and_then(PdfObj::as_dict) else {
                return PageTextLayer::default();
            };
            let mut content_bytes = Vec::new();
            if let Some(contents) = page_dict.get("Contents") {
                match doc.resolve(contents) {
                    Some(PdfObj::Array(arr)) => {
                        for item in arr {
                            if let Some(chunk) = doc.stream_bytes(item) {
                                if !content_bytes.is_empty() {
                                    content_bytes.push(b'\n');
                                }
                                content_bytes.extend_from_slice(&chunk);
                            }
                        }
                    }
                    Some(stream_obj) => {
                        if let Some(chunk) = doc.stream_bytes(stream_obj) {
                            content_bytes = chunk;
                        }
                    }
                    None => {}
                }
            }
            if !content_bytes.is_empty() {
                extractor.execute_stream(&content_bytes, resources.as_ref(), IDENTITY, 0);
            }
            extractor.finish()
        })
        .collect()
}

fn expand_bbox(target: &mut Option<(f32, f32, f32, f32)>, add: (f32, f32, f32, f32)) {
    *target = Some(match *target {
        Some((l, t, r, b)) => (l.min(add.0), t.min(add.1), r.max(add.2), b.max(add.3)),
        None => add,
    });
}

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn mul_mat(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn apply_mat(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

#[derive(Clone, Debug)]
enum ContentToken {
    Num(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<ContentToken>),
    Dict(HashMap<String, ContentToken>),
    Op(String),
}

impl ContentToken {
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }
}

fn pop_matrix(ops: &[ContentToken]) -> Option<[f64; 6]> {
    if ops.len() < 6 {
        return None;
    }
    let s = &ops[ops.len() - 6..];
    Some([
        s[0].as_f64()?,
        s[1].as_f64()?,
        s[2].as_f64()?,
        s[3].as_f64()?,
        s[4].as_f64()?,
        s[5].as_f64()?,
    ])
}

fn pop_pair(ops: &[ContentToken]) -> Option<(f64, f64)> {
    if ops.len() < 2 {
        return None;
    }
    Some((ops[ops.len() - 2].as_f64()?, ops[ops.len() - 1].as_f64()?))
}

fn tokenize_content(bytes: &[u8]) -> Vec<ContentToken> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(tok) = next_content_token(bytes, &mut pos) {
        out.push(tok);
    }
    out
}

fn next_content_token(bytes: &[u8], pos: &mut usize) -> Option<ContentToken> {
    skip_ws_and_comments(bytes, pos);
    if *pos >= bytes.len() {
        return None;
    }
    match bytes[*pos] {
        b'/' => Some(ContentToken::Name(parse_name(bytes, pos))),
        b'(' => Some(ContentToken::Str(parse_literal_string(bytes, pos))),
        b'<' => {
            if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'<' {
                *pos += 2;
                let mut map = HashMap::new();
                loop {
                    skip_ws_and_comments(bytes, pos);
                    if *pos >= bytes.len() {
                        break;
                    }
                    if bytes[*pos..].starts_with(b">>") {
                        *pos += 2;
                        break;
                    }
                    if bytes[*pos] != b'/' {
                        *pos += 1;
                        continue;
                    }
                    let key = parse_name(bytes, pos);
                    if let Some(val) = next_content_token(bytes, pos) {
                        map.insert(key, val);
                    }
                }
                Some(ContentToken::Dict(map))
            } else {
                Some(ContentToken::Str(parse_hex_string(bytes, pos)))
            }
        }
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws_and_comments(bytes, pos);
                if *pos >= bytes.len() {
                    break;
                }
                if bytes[*pos] == b']' {
                    *pos += 1;
                    break;
                }
                if let Some(tok) = next_content_token(bytes, pos) {
                    items.push(tok);
                } else {
                    break;
                }
            }
            Some(ContentToken::Array(items))
        }
        b']' | b'>' => {
            *pos += 1;
            next_content_token(bytes, pos)
        }
        _ => {
            let word = parse_word(bytes, pos);
            if let Ok(n) = word.parse::<f64>()
                && n.is_finite()
            {
                Some(ContentToken::Num(n))
            } else {
                Some(ContentToken::Op(word))
            }
        }
    }
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0C)
}

fn is_delim(b: u8) -> bool {
    is_ws(b)
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn skip_ws_and_comments(bytes: &[u8], pos: &mut usize) {
    let len = bytes.len();
    while *pos < len {
        if is_ws(bytes[*pos]) {
            *pos += 1;
        } else if bytes[*pos] == b'%' {
            while *pos < len && bytes[*pos] != b'\n' && bytes[*pos] != b'\r' {
                *pos += 1;
            }
        } else {
            break;
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn try_parse_obj_header(bytes: &[u8], pos: &mut usize) -> Option<(u32, u16)> {
    let start = *pos;
    let w1 = parse_word(bytes, pos);
    let num: u32 = w1.parse().ok()?;
    skip_ws_and_comments(bytes, pos);
    let w2 = parse_word(bytes, pos);
    let gen_num: u16 = w2.parse().ok()?;
    skip_ws_and_comments(bytes, pos);
    let w3 = parse_word(bytes, pos);
    if w3 == "obj" {
        Some((num, gen_num))
    } else {
        *pos = start;
        None
    }
}

fn parse_word(bytes: &[u8], pos: &mut usize) -> String {
    let start = *pos;
    while *pos < bytes.len() && !is_delim(bytes[*pos]) {
        *pos += 1;
    }
    String::from_utf8_lossy(&bytes[start..*pos]).into_owned()
}

fn parse_name(bytes: &[u8], pos: &mut usize) -> String {
    if *pos < bytes.len() && bytes[*pos] == b'/' {
        *pos += 1;
    }
    let mut out = Vec::new();
    while *pos < bytes.len() && !is_delim(bytes[*pos]) {
        if bytes[*pos] == b'#'
            && *pos + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[*pos + 1]), hex_val(bytes[*pos + 2]))
        {
            out.push((h << 4) | l);
            *pos += 3;
        } else {
            out.push(bytes[*pos]);
            *pos += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_hex_string(bytes: &[u8], pos: &mut usize) -> Vec<u8> {
    if *pos < bytes.len() && bytes[*pos] == b'<' {
        *pos += 1;
    }
    let mut nibbles = Vec::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        if b == b'>' {
            break;
        }
        if let Some(v) = hex_val(b) {
            nibbles.push(v);
        }
    }
    let mut out = Vec::with_capacity(nibbles.len().div_ceil(2));
    for pair in nibbles.chunks(2) {
        let hi = pair[0];
        let lo = pair.get(1).copied().unwrap_or(0);
        out.push((hi << 4) | lo);
    }
    out
}

fn parse_literal_string(bytes: &[u8], pos: &mut usize) -> Vec<u8> {
    if *pos < bytes.len() && bytes[*pos] == b'(' {
        *pos += 1;
    }
    let mut out = Vec::new();
    let mut depth = 1usize;
    while *pos < bytes.len() && depth > 0 {
        let b = bytes[*pos];
        *pos += 1;
        match b {
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(b')');
                }
            }
            b'\\' if *pos < bytes.len() => {
                let esc = bytes[*pos];
                *pos += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    b'\r' => {
                        if *pos < bytes.len() && bytes[*pos] == b'\n' {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut val = (esc - b'0') as u32;
                        for _ in 0..2 {
                            if *pos < bytes.len() && (b'0'..=b'7').contains(&bytes[*pos]) {
                                val = (val << 3) | (bytes[*pos] - b'0') as u32;
                                *pos += 1;
                            } else {
                                break;
                            }
                        }
                        out.push((val & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_value(bytes: &[u8], pos: &mut usize) -> Option<PdfObj> {
    skip_ws_and_comments(bytes, pos);
    if *pos >= bytes.len() {
        return None;
    }
    match bytes[*pos] {
        b'/' => Some(PdfObj::Name(parse_name(bytes, pos))),
        b'(' => {
            let _ = parse_literal_string(bytes, pos);
            Some(PdfObj::Str)
        }
        b'<' => {
            if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'<' {
                *pos += 2;
                let mut map = HashMap::new();
                loop {
                    skip_ws_and_comments(bytes, pos);
                    if *pos >= bytes.len() {
                        break;
                    }
                    if bytes[*pos..].starts_with(b">>") {
                        *pos += 2;
                        break;
                    }
                    if bytes[*pos] != b'/' {
                        *pos += 1;
                        continue;
                    }
                    let key = parse_name(bytes, pos);
                    if let Some(val) = parse_value(bytes, pos) {
                        map.insert(key, val);
                    }
                }
                Some(PdfObj::Dict(map))
            } else {
                let _ = parse_hex_string(bytes, pos);
                Some(PdfObj::Str)
            }
        }
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws_and_comments(bytes, pos);
                if *pos >= bytes.len() {
                    break;
                }
                if bytes[*pos] == b']' {
                    *pos += 1;
                    break;
                }
                if let Some(val) = parse_value(bytes, pos) {
                    items.push(val);
                } else {
                    break;
                }
            }
            Some(PdfObj::Array(items))
        }
        _ => {
            let word = parse_word(bytes, pos);
            match word.as_str() {
                "true" | "false" => Some(PdfObj::Bool),
                "null" => Some(PdfObj::Null),
                _ => {
                    if let Ok(num) = word.parse::<i64>() {
                        // Look ahead for indirect reference `<num> <gen> R`.
                        if num >= 0 {
                            let saved = *pos;
                            skip_ws_and_comments(bytes, pos);
                            let g_word = parse_word(bytes, pos);
                            if let Ok(gen_num) = g_word.parse::<u16>() {
                                skip_ws_and_comments(bytes, pos);
                                let r_word = parse_word(bytes, pos);
                                if r_word == "R" {
                                    return Some(PdfObj::Ref(ObjId(num as u32, gen_num)));
                                }
                            }
                            *pos = saved;
                        }
                        Some(PdfObj::Int(num))
                    } else if let Ok(real) = word.parse::<f64>() {
                        Some(PdfObj::Real(real))
                    } else {
                        Some(PdfObj::Null)
                    }
                }
            }
        }
    }
}
