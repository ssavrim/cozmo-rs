//! Wwise v120 HIRC, media indexes and SoundbanksInfo XML.
use crate::{Error, Result, config};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
const MAX_BANK_BYTES: usize = 256 << 20;
const MAX_TOTAL_BANK_BYTES: usize = 512 << 20;
const MAX_MEDIA_BYTES: usize = 64 << 20;
const MAX_XML_BYTES: usize = 32 << 20;
const MAX_XML_NODES: usize = 500_000;
/// The longest chain of parents followed in a hierarchy.
const MAX_PARENTS: usize = 64;
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub id: u32,
    pub kind: u8,
    pub bank: String,
    pub parent_id: u32,
    pub props: BTreeMap<u8, f64>,
    pub ranges: BTreeMap<u8, (f64, f64)>,
    pub children: Vec<u32>,
    pub source_id: u32,
    pub plugin_id: u32,
    pub stream_type: u8,
    pub media_size: u32,
    pub loop_count: u16,
    pub avoid_repeat: u16,
    pub random_mode: u8,
    pub mode: u8,
    pub playlist: Vec<(u32, i32)>,
    pub default_switch: u32,
    pub switches: BTreeMap<u32, Vec<u32>>,
    pub action_type: u8,
    pub scope: u8,
    pub target_id: u32,
    pub exceptions: Vec<u32>,
    pub seek_relative: bool,
    pub seek_value: f32,
    pub seek_min: f32,
    pub seek_max: f32,
    pub action_ids: Vec<u32>,
}
#[derive(Debug, Clone)]
pub struct EmbeddedMedia {
    pub bank_path: PathBuf,
    pub offset: u64,
    pub size: u32,
}
#[derive(Debug, Default)]
pub struct Hierarchy {
    pub objects: BTreeMap<u32, Node>,
    pub media: BTreeMap<u32, EmbeddedMedia>,
    pub unreadable: BTreeMap<u32, String>,
    pub banks: Vec<PathBuf>,
}
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or(Error::LengthOverflow)?;
        let b = self.data.get(self.pos..end).ok_or(Error::Truncated)?;
        self.pos = end;
        Ok(b)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n)?;
        Ok(())
    }
    fn var(&mut self) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..5 {
            let b = self.u8()?;
            v = v.checked_mul(128).ok_or(Error::LengthOverflow)? | u32::from(b & 127);
            if b & 128 == 0 {
                return Ok(v);
            }
        }
        Err(Error::Invalid("Wwise varint"))
    }
    fn ids(&mut self, n: usize) -> Result<Vec<u32>> {
        if n > (self.data.len() - self.pos) / 4 {
            return Err(Error::Truncated);
        }
        (0..n).map(|_| self.u32()).collect()
    }
    fn children(&mut self) -> Result<Vec<u32>> {
        let n = self.u32()? as usize;
        self.ids(n)
    }
    fn exceptions(&mut self) -> Result<Vec<u32>> {
        let n = self.u32()?;
        let mut ids = vec![];
        for _ in 0..n {
            ids.push(self.u32()?);
            self.u8()?;
        }
        Ok(ids)
    }
    fn finite_f32(&mut self) -> Result<f32> {
        let n = self.f32()?;
        if !n.is_finite() {
            return Err(Error::Invalid("Wwise float"));
        }
        Ok(n)
    }
    fn value(&mut self, id: u8) -> Result<f64> {
        if matches!(id,0x0f|0x10|0x3a|0x2d..=0x35|0x37..=0x39) {
            Ok(self.i32()? as f64)
        } else {
            Ok(f64::from(self.finite_f32()?))
        }
    }
    fn props(&mut self, node: &mut Node) -> Result<()> {
        let n = self.u8()? as usize;
        let ids = self.take(n)?.to_vec();
        for id in ids {
            node.props.insert(id, self.value(id)?);
        }
        let n = self.u8()? as usize;
        let ids = self.take(n)?.to_vec();
        for id in ids {
            let low = self.value(id)?;
            let high = self.value(id)?;
            node.ranges.insert(id, (low, high));
        }
        Ok(())
    }
    fn rtpc(&mut self) -> Result<()> {
        for _ in 0..self.u16()? {
            self.u32()?;
            self.u8()?;
            self.u8()?;
            self.var()?;
            self.u32()?;
            self.u8()?;
            let n = self.u16()? as usize;
            self.skip(n * 12)?;
        }
        Ok(())
    }
    fn node_base(&mut self, node: &mut Node, feedback: bool) -> Result<()> {
        self.u8()?;
        let fx = self.u8()? as usize;
        if fx > 0 {
            self.u8()?;
            self.skip(fx * 7)?;
        }
        self.u8()?;
        self.u32()?;
        node.parent_id = self.u32()?;
        self.u8()?;
        self.props(node)?;
        let bits = self.u8()?;
        if bits & 1 != 0 && bits & 8 != 0 {
            let bits3d = self.u8()?;
            self.u32()?;
            if bits3d & 3 != 1 {
                self.u8()?;
                self.i32()?;
                let vertices = self.u32()? as usize;
                self.skip(vertices * 16)?;
                let n = self.u32()? as usize;
                self.skip(n * 20)?;
            }
        }
        if self.u8()? & 8 != 0 {
            self.skip(16)?;
        }
        self.skip(6)?;
        for _ in 0..self.u32()? {
            self.u32()?;
            self.u8()?;
            let n = self.u16()? as usize;
            self.skip(n * 8)?;
        }
        self.rtpc()?;
        if feedback {
            self.u32()?;
        }
        Ok(())
    }
}
fn read_object(data: &[u8], kind: u8, id: u32, feedback: bool) -> Result<Node> {
    let mut r = Reader { data, pos: 0 };
    let mut n = Node {
        id,
        kind,
        loop_count: 1,
        ..Default::default()
    };
    match kind {
        4 => {
            n.action_ids = r.children()?;
        }
        3 => {
            let action = r.u16()?;
            n.action_type = (action >> 8) as u8;
            n.scope = action as u8;
            n.target_id = r.u32()?;
            r.u8()?;
            r.props(&mut n)?;
            match n.action_type {
                4 => {
                    r.u8()?;
                    r.u32()?;
                }
                1 => {
                    r.u8()?;
                    n.exceptions = r.exceptions()?;
                }
                30 => {
                    n.seek_relative = r.u8()? != 0;
                    n.seek_value = r.finite_f32()?;
                    n.seek_min = r.finite_f32()?;
                    n.seek_max = r.finite_f32()?;
                    r.u8()?;
                    n.exceptions = r.exceptions()?;
                }
                _ => r.pos = data.len(),
            }
        }
        2 => {
            n.plugin_id = r.u32()?;
            n.stream_type = r.u8()?;
            n.source_id = r.u32()?;
            n.media_size = r.u32()?;
            r.u8()?;
            if matches!(n.plugin_id & 15, 2 | 5) {
                let size = r.u32()? as usize;
                r.skip(size)?;
            }
            r.node_base(&mut n, feedback)?;
        }
        5 => {
            r.node_base(&mut n, feedback)?;
            n.loop_count = r.u16()?;
            r.u16()?;
            r.u16()?;
            r.f32()?;
            r.f32()?;
            r.f32()?;
            n.avoid_repeat = r.u16()?;
            r.u8()?;
            n.random_mode = r.u8()?;
            n.mode = r.u8()?;
            r.u8()?;
            n.children = r.children()?;
            for _ in 0..r.u16()? {
                n.playlist.push((r.u32()?, r.i32()?));
            }
        }
        6 => {
            r.node_base(&mut n, feedback)?;
            r.u8()?;
            r.u32()?;
            n.default_switch = r.u32()?;
            r.u8()?;
            n.children = r.children()?;
            for _ in 0..r.u32()? {
                let id = r.u32()?;
                n.switches.insert(id, r.children()?);
            }
            let count = r.u32()? as usize;
            r.skip(count * 14)?;
        }
        9 => {
            r.node_base(&mut n, feedback)?;
            n.children = r.children()?;
            for _ in 0..r.u32()? {
                r.u32()?;
                r.rtpc()?;
                r.u32()?;
                r.u8()?;
                for _ in 0..r.u32()? {
                    r.u32()?;
                    let count = r.u32()? as usize;
                    r.skip(count * 12)?;
                }
            }
            r.u8()?;
        }
        7 => {
            r.node_base(&mut n, feedback)?;
            n.children = r.children()?;
        }
        _ => r.pos = data.len(),
    }
    if r.pos != data.len() {
        return Err(Error::Detail(format!(
            "{} unread Wwise bytes",
            data.len() - r.pos
        )));
    }
    Ok(n)
}
impl Hierarchy {
    pub fn load(paths: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let mut h = Self::default();
        let mut remaining = MAX_TOTAL_BANK_BYTES;
        for p in paths {
            let bytes = config::read_capped(&p, MAX_BANK_BYTES.min(remaining))?;
            remaining -= bytes.len();
            h.add_bytes(&bytes, &p)?;
        }
        Ok(h)
    }
    pub fn add_bank(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let bytes = config::read_capped(path, MAX_BANK_BYTES)?;
        self.add_bytes(&bytes, path)
    }
    pub fn add_bytes(&mut self, bytes: &[u8], path: &Path) -> Result<()> {
        let mut r = Reader {
            data: bytes,
            pos: 0,
        };
        let mut feedback = false;
        let mut header = false;
        let mut data = None;
        let mut index = vec![];
        let mut hirc = None;
        while r.pos < bytes.len() {
            let tag = r.take(4)?;
            let size = r.u32()? as usize;
            let offset = r.pos;
            let body = r.take(size)?;
            match tag {
                b"BKHD" => {
                    let mut r = Reader { data: body, pos: 0 };
                    if r.u32()? != 120 {
                        return Err(Error::Invalid("Wwise bank version; expected 120"));
                    }
                    r.u32()?;
                    r.u32()?;
                    feedback = r.u32()? & 1 != 0;
                    header = true;
                }
                b"DIDX" => {
                    if size % 12 != 0 {
                        return Err(Error::Invalid("Wwise DIDX"));
                    }
                    let mut r = Reader { data: body, pos: 0 };
                    while r.pos < body.len() {
                        index.push((r.u32()?, r.u32()?, r.u32()?));
                    }
                }
                b"DATA" => data = Some((offset, size)),
                b"HIRC" => hirc = Some(body),
                _ => {}
            }
        }
        if !header {
            return Err(Error::Invalid("Wwise bank header"));
        }
        if let Some((base, len)) = data {
            for (id, offset, size) in index {
                if offset as usize + size as usize > len {
                    return Err(Error::Truncated);
                }
                self.media.entry(id).or_insert(EmbeddedMedia {
                    bank_path: path.into(),
                    offset: (base + offset as usize) as u64,
                    size,
                });
            }
        }
        if let Some(bytes) = hirc {
            let mut r = Reader {
                data: bytes,
                pos: 0,
            };
            let n = r.u32()?;
            for _ in 0..n {
                let kind = r.u8()?;
                let size = r.u32()? as usize;
                if size < 4 {
                    return Err(Error::Invalid("Wwise object size"));
                }
                let id = r.u32()?;
                let body = r.take(size - 4)?;
                let mut node = match read_object(body, kind, id, feedback) {
                    Ok(n) => n,
                    Err(e) => {
                        self.unreadable.insert(id, e.to_string());
                        Node {
                            id,
                            kind,
                            ..Default::default()
                        }
                    }
                };
                node.bank = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                self.objects.entry(id).or_insert(node);
            }
        }
        self.banks.push(path.into());
        Ok(())
    }
    pub fn parents(&self, id: u32) -> Vec<&Node> {
        let mut seen = BTreeSet::new();
        let mut out = vec![];
        let mut id = id;
        while let Some(n) = self.objects.get(&id) {
            if out.len() >= MAX_PARENTS || !seen.insert(id) {
                break;
            }
            out.push(n);
            id = n.parent_id;
        }
        out
    }
}
#[derive(Debug)]
pub struct MediaStore {
    pub hierarchy: Hierarchy,
    files: BTreeMap<u32, PathBuf>,
}
impl MediaStore {
    pub fn new(directory: impl AsRef<Path>, hierarchy: Hierarchy) -> Result<Self> {
        let mut files = BTreeMap::new();
        for file in crate::config::files(directory, "wem")? {
            if let Some(id) = file
                .file_stem()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse().ok())
            {
                files.entry(id).or_insert(file);
            }
        }
        Ok(Self { hierarchy, files })
    }
    pub fn read(&self, id: u32) -> Result<Vec<u8>> {
        if let Some(path) = self.files.get(&id) {
            return config::read_capped(path, MAX_MEDIA_BYTES);
        }
        let media = self
            .hierarchy
            .media
            .get(&id)
            .ok_or(Error::Invalid("Wwise media ID"))?;
        if media.size as usize > MAX_MEDIA_BYTES {
            return Err(Error::LengthOverflow);
        }
        let mut f = std::fs::File::open(&media.bank_path)?;
        f.seek(SeekFrom::Start(media.offset))?;
        let mut bytes = vec![0; media.size as usize];
        f.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}
#[derive(Debug, Clone, Default)]
pub struct InfoNode {
    pub tag: String,
    pub attributes: BTreeMap<String, String>,
    pub text: String,
    pub children: Vec<InfoNode>,
}
impl InfoNode {
    pub fn parse(text: &str) -> Result<Self> {
        use quick_xml::events::Event;
        let mut reader = quick_xml::Reader::from_str(text);
        let mut stack = vec![Self::default()];
        let mut nodes = 0;
        loop {
            match reader
                .read_event()
                .map_err(|e| Error::Detail(e.to_string()))?
            {
                Event::Start(e) | Event::Empty(e) => {
                    let empty = text
                        .as_bytes()
                        .get(reader.buffer_position().saturating_sub(2) as usize)
                        == Some(&b'/');
                    nodes += 1;
                    if nodes > MAX_XML_NODES {
                        return Err(Error::LengthOverflow);
                    }
                    let mut node = Self {
                        tag: String::from_utf8_lossy(e.name().as_ref()).into_owned(),
                        ..Default::default()
                    };
                    for a in e.attributes() {
                        let a = a.map_err(|e| Error::Detail(e.to_string()))?;
                        node.attributes.insert(
                            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map_err(|e| Error::Detail(e.to_string()))?
                                .into_owned(),
                        );
                    }
                    if empty {
                        stack.last_mut().unwrap().children.push(node);
                    } else {
                        if stack.len() > 128 {
                            return Err(Error::Invalid("XML nesting depth"));
                        }
                        stack.push(node);
                    }
                }
                Event::Text(e) => stack.last_mut().unwrap().text.push_str(
                    &e.xml10_content()
                        .map_err(|e| Error::Detail(e.to_string()))?,
                ),
                // Entity references arrive apart from the surrounding text.
                Event::GeneralRef(e) => {
                    let text = &mut stack.last_mut().unwrap().text;
                    if let Some(c) = e
                        .resolve_char_ref()
                        .map_err(|e| Error::Detail(e.to_string()))?
                    {
                        text.push(c);
                    } else {
                        let name = e.decode().map_err(|e| Error::Detail(e.to_string()))?;
                        text.push_str(
                            quick_xml::escape::resolve_predefined_entity(&name)
                                .ok_or(Error::Invalid("XML entity"))?,
                        );
                    }
                }
                Event::End(_) => {
                    if stack.len() < 2 {
                        return Err(Error::Invalid("XML nesting"));
                    }
                    let mut node = stack.pop().unwrap();
                    node.text = node.text.trim().to_owned();
                    stack.last_mut().unwrap().children.push(node);
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if stack.len() != 1 {
            return Err(Error::Truncated);
        }
        let mut root = stack.pop().unwrap();
        root.text = root.text.trim().to_owned();
        Ok(root)
    }
    pub fn child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|c| c.tag == name)
    }
    pub fn descendants<'a>(&'a self, name: &str) -> Vec<&'a Self> {
        let mut out = vec![];
        if self.tag == name {
            out.push(self);
        }
        for c in &self.children {
            out.extend(c.descendants(name));
        }
        out
    }
}
pub fn load_soundbanksinfo(path: impl AsRef<Path>) -> Result<InfoNode> {
    InfoNode::parse(config::utf8(&config::read_capped(path, MAX_XML_BYTES)?)?)
}
