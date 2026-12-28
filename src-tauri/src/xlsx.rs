use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use std::fmt::Write as FmtWrite;
use std::io::{Read, Write};
use std::sync::OnceLock;

const MAX_XML_BYTES: usize = 32 * 1024 * 1024;

const CONTENT_TYPES_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
    r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
    r#"<Default Extension="xml" ContentType="application/xml"/>"#,
    r#"<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
    r#"<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
    r#"<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#,
    r#"<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>"#,
    r#"</Types>"#,
);

const ROOT_RELS_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>"#,
    r#"</Relationships>"#,
);

const WORKBOOK_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
    r#"<sheets><sheet name="日志" sheetId="1" r:id="rId1"/></sheets>"#,
    r#"</workbook>"#,
);

const WORKBOOK_RELS_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>"#,
    r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
    r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>"#,
    r#"</Relationships>"#,
);

const STYLES_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
    r#"<numFmts count="2">"#,
    r#"<numFmt numFmtId="164" formatCode="yyyy-mm-dd hh:mm:ss"/>"#,
    r#"<numFmt numFmtId="165" formatCode="0.0"/>"#,
    r#"</numFmts>"#,
    r#"<fonts count="2">"#,
    r#"<font><sz val="11"/><name val="Calibri"/></font>"#,
    r#"<font><b/><sz val="11"/><name val="Calibri"/></font>"#,
    r#"</fonts>"#,
    r#"<fills count="2">"#,
    r#"<fill><patternFill patternType="none"/></fill>"#,
    r#"<fill><patternFill patternType="gray125"/></fill>"#,
    r#"</fills>"#,
    r#"<borders count="1">"#,
    r#"<border><left/><right/><top/><bottom/><diagonal/></border>"#,
    r#"</borders>"#,
    r#"<cellStyleXfs count="1">"#,
    r#"<xf numFmtId="0" fontId="0" fillId="0" borderId="0"/>"#,
    r#"</cellStyleXfs>"#,
    r#"<cellXfs count="5">"#,
    r#"<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>"#,
    r#"<xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/>"#,
    r#"<xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1" applyAlignment="1"><alignment horizontal="left"/></xf>"#,
    r#"<xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>"#,
    r#"<xf numFmtId="1" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>"#,
    r#"</cellXfs>"#,
    r#"<cellStyles count="1">"#,
    r#"<cellStyle name="Normal" xfId="0" builtinId="0"/>"#,
    r#"</cellStyles>"#,
    r#"</styleSheet>"#,
);

const SHARED_STRINGS_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="6" uniqueCount="6">"#,
    r#"<si><t>时间</t></si>"#,
    r#"<si><t>内存占用%</t></si>"#,
    r#"<si><t>上行B/s</t></si>"#,
    r#"<si><t>下行B/s</t></si>"#,
    r#"<si><t>CPU温度</t></si>"#,
    r#"<si><t>显卡温度</t></si>"#,
    r#"</sst>"#,
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) year: i32,
    pub(crate) month: u32,
    pub(crate) day: u32,
    pub(crate) hour: u32,
    pub(crate) minute: u32,
    pub(crate) second: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub(crate) stamp: Stamp,
    pub(crate) mem_percent: Option<f64>,
    pub(crate) up_bps: u64,
    pub(crate) down_bps: u64,
    pub(crate) cpu_c: Option<f64>,
    pub(crate) gpu_c: Option<f64>,
}

pub(crate) fn write_rows(rows: &[Row]) -> Result<Vec<u8>, String> {
    let sheet_xml = build_sheet_xml(rows)?;
    let (dos_time, dos_date) = dos_time_date(rows.last().map(|row| row.stamp));
    let sheet_entry = prepare_entry("xl/worksheets/sheet1.xml", sheet_xml.as_bytes())?;
    write_zip_prepared(static_entries(), &sheet_entry, dos_time, dos_date)
}

pub(crate) fn read_rows(bytes: &[u8]) -> Result<Vec<Row>, String> {
    let zip = ZipArchive::parse(bytes)?;
    let rels = zip
        .read_entry("xl/_rels/workbook.xml.rels")
        .ok()
        .flatten()
        .and_then(|raw| String::from_utf8(raw).ok());
    let sheet_path = rels
        .as_deref()
        .and_then(|xml| find_rel_target(xml, "/worksheet"))
        .unwrap_or_else(|| "xl/worksheets/sheet1.xml".into());
    let shared_path = rels
        .as_deref()
        .and_then(|xml| find_rel_target(xml, "/sharedStrings"))
        .unwrap_or_else(|| "xl/sharedStrings.xml".into());

    let sheet_bytes = zip
        .read_entry(&sheet_path)?
        .ok_or_else(|| format!("xlsx 缺少工作表 {sheet_path}"))?;
    let sheet_xml = String::from_utf8(sheet_bytes).map_err(|err| err.to_string())?;

    let shared_strings = match zip.read_entry(&shared_path)? {
        Some(raw) => {
            let text = String::from_utf8(raw).map_err(|err| err.to_string())?;
            parse_shared_strings(&text)
        }
        None => Vec::new(),
    };

    Ok(parse_sheet_rows(&sheet_xml, &shared_strings))
}

fn build_sheet_xml(rows: &[Row]) -> Result<String, String> {
    let last_row = rows.len() + 1;
    let mut xml = String::with_capacity(1024 + rows.len() * 240);
    xml.push_str(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#);
    xml.push_str(r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#);
    let _ = write!(xml, r#"<dimension ref="A1:F{last_row}"/>"#);
    xml.push_str(
        r#"<sheetViews><sheetView tabSelected="1" workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews>"#,
    );
    xml.push_str(r#"<sheetFormatPr defaultRowHeight="18"/>"#);
    xml.push_str(concat!(
        r#"<cols>"#,
        r#"<col min="1" max="1" width="24" customWidth="1"/>"#,
        r#"<col min="2" max="2" width="13" customWidth="1"/>"#,
        r#"<col min="3" max="3" width="14" customWidth="1"/>"#,
        r#"<col min="4" max="4" width="14" customWidth="1"/>"#,
        r#"<col min="5" max="5" width="12" customWidth="1"/>"#,
        r#"<col min="6" max="6" width="12" customWidth="1"/>"#,
        r#"</cols>"#,
    ));
    xml.push_str("<sheetData>");
    xml.push_str(concat!(
        r#"<row r="1">"#,
        r#"<c r="A1" t="s" s="1"><v>0</v></c>"#,
        r#"<c r="B1" t="s" s="1"><v>1</v></c>"#,
        r#"<c r="C1" t="s" s="1"><v>2</v></c>"#,
        r#"<c r="D1" t="s" s="1"><v>3</v></c>"#,
        r#"<c r="E1" t="s" s="1"><v>4</v></c>"#,
        r#"<c r="F1" t="s" s="1"><v>5</v></c>"#,
        r#"</row>"#,
    ));

    for (index, row) in rows.iter().enumerate() {
        let r = index + 2;
        let serial = stamp_to_excel_serial(row.stamp).ok_or("无效的日志时间戳")?;
        let _ = write!(
            xml,
            r#"<row r="{r}"><c r="A{r}" s="2"><v>{serial}</v></c>"#
        );
        if let Some(mem) = row.mem_percent.filter(|v| v.is_finite()) {
            let mem = normalize_1dp(mem);
            let _ = write!(xml, r#"<c r="B{r}" s="3"><v>{mem:.1}</v></c>"#);
        }
        let _ = write!(
            xml,
            r#"<c r="C{r}" s="4"><v>{}</v></c><c r="D{r}" s="4"><v>{}</v></c>"#,
            row.up_bps, row.down_bps
        );
        if let Some(cpu) = row.cpu_c.filter(|v| v.is_finite()) {
            let cpu = normalize_1dp(cpu);
            let _ = write!(xml, r#"<c r="E{r}" s="3"><v>{cpu:.1}</v></c>"#);
        }
        if let Some(gpu) = row.gpu_c.filter(|v| v.is_finite()) {
            let gpu = normalize_1dp(gpu);
            let _ = write!(xml, r#"<c r="F{r}" s="3"><v>{gpu:.1}</v></c>"#);
        }
        xml.push_str("</row>");
    }

    xml.push_str("</sheetData></worksheet>");
    Ok(xml)
}

fn normalize_1dp(value: f64) -> f64 {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

pub(crate) fn stamp_to_excel_serial(stamp: Stamp) -> Option<f64> {
    if stamp.hour >= 24 || stamp.minute >= 60 || stamp.second >= 60 {
        return None;
    }
    let unix_days = super::journal::days_from_civil(stamp.year, stamp.month, stamp.day)?;
    // Excel 1900 date system: 1900-03-01 is 61 (after fake 1900-02-29 = 60), 1970-01-01 is 25569.
    let serial_day = if unix_days >= -25_508 {
        unix_days + 25_569
    } else {
        unix_days + 25_568
    };
    if serial_day < 1 {
        return None;
    }
    let secs = u64::from(stamp.hour) * 3600 + u64::from(stamp.minute) * 60 + u64::from(stamp.second);
    Some(serial_day as f64 + (secs as f64) / 86_400.0)
}

pub(crate) fn excel_serial_to_stamp(serial: f64) -> Option<Stamp> {
    if !serial.is_finite() || serial < 1.0 || serial > 2_958_466.0 {
        return None;
    }
    let whole = serial.floor();
    let frac = serial - whole;
    let mut serial_day = whole as i32;
    let mut secs = (frac * 86_400.0).round() as u32;
    if secs >= 86_400 {
        secs -= 86_400;
        serial_day += 1;
    }
    let unix_days = if serial_day >= 61 {
        serial_day - 25_569
    } else if serial_day <= 59 {
        serial_day - 25_568
    } else {
        return None;
    };
    let (year, month, day) = super::journal::civil_from_days(unix_days);
    Some(Stamp {
        year,
        month,
        day,
        hour: secs / 3600,
        minute: (secs % 3600) / 60,
        second: secs % 60,
    })
}

fn parse_stamp_str(raw: &str) -> Option<Stamp> {
    let trimmed = raw.trim();
    let (date_part, time_part) = trimmed
        .split_once(' ')
        .or_else(|| trimmed.split_once('T'))?;
    let sep = if date_part.contains('-') { '-' } else { '/' };
    let mut date_it = date_part.split(sep);
    let year: i32 = date_it.next()?.parse().ok()?;
    let month: u32 = date_it.next()?.parse().ok()?;
    let day: u32 = date_it.next()?.parse().ok()?;
    if date_it.next().is_some() {
        return None;
    }
    super::journal::days_from_civil(year, month, day)?;

    let mut time_it = time_part.trim().split(':');
    let hour: u32 = time_it.next()?.parse().ok()?;
    let minute: u32 = time_it.next()?.parse().ok()?;
    let second: u32 = match time_it.next() {
        Some(sec) => sec.split('.').next()?.parse().ok()?,
        None => 0,
    };
    if time_it.next().is_some() || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    Some(Stamp {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

fn dos_time_date(stamp: Option<Stamp>) -> (u16, u16) {
    let Some(s) = stamp else {
        return (0, (1 << 5) | 1);
    };
    let year = (s.year - 1980).clamp(0, 127) as u16;
    let month = s.month.clamp(1, 12) as u16;
    let day = s.day.clamp(1, 31) as u16;
    let hour = s.hour.min(23) as u16;
    let minute = s.minute.min(59) as u16;
    let sec2 = (s.second.min(59) / 2) as u16;
    let time = (hour << 11) | (minute << 5) | sec2;
    let date = (year << 9) | (month << 5) | day;
    (time, date)
}

struct PreparedEntry {
    name: &'static [u8],
    method: u16,
    crc: u32,
    payload: Vec<u8>,
    uncomp_size: u32,
}

fn prepare_entry(name: &'static str, raw: &[u8]) -> Result<PreparedEntry, String> {
    let crc = crc32fast::hash(raw);
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw).map_err(|err| err.to_string())?;
    let deflated = encoder.finish().map_err(|err| err.to_string())?;
    let (method, payload) = if deflated.len() < raw.len() {
        (8, deflated)
    } else {
        (0, raw.to_vec())
    };
    let uncomp_size = u32::try_from(raw.len()).map_err(|_| "xlsx 条目过大")?;
    Ok(PreparedEntry {
        name: name.as_bytes(),
        method,
        crc,
        payload,
        uncomp_size,
    })
}

fn static_entries() -> &'static [PreparedEntry] {
    static ENTRIES: OnceLock<Vec<PreparedEntry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        let raw_entries: [(&'static str, &'static [u8]); 6] = [
            ("[Content_Types].xml", CONTENT_TYPES_XML.as_bytes()),
            ("_rels/.rels", ROOT_RELS_XML.as_bytes()),
            ("xl/workbook.xml", WORKBOOK_XML.as_bytes()),
            ("xl/_rels/workbook.xml.rels", WORKBOOK_RELS_XML.as_bytes()),
            ("xl/styles.xml", STYLES_XML.as_bytes()),
            ("xl/sharedStrings.xml", SHARED_STRINGS_XML.as_bytes()),
        ];
        raw_entries
            .into_iter()
            .map(|(name, raw)| prepare_entry(name, raw).expect("static xlsx entry"))
            .collect()
    })
}

struct CentralEntry<'a> {
    name: &'a [u8],
    method: u16,
    crc: u32,
    comp_size: u32,
    uncomp_size: u32,
    lfh_offset: u32,
}

fn write_zip_prepared(
    static_parts: &[PreparedEntry],
    sheet_part: &PreparedEntry,
    dos_time: u16,
    dos_date: u16,
) -> Result<Vec<u8>, String> {
    let total_entries = static_parts.len() + 1;
    let est_size = static_parts
        .iter()
        .map(|e| e.payload.len() + 128)
        .sum::<usize>()
        + sheet_part.payload.len()
        + 256;
    let mut out = Vec::with_capacity(est_size);
    let mut cd_entries = Vec::with_capacity(total_entries);

    for entry in static_parts.iter().chain(std::iter::once(sheet_part)) {
        let lfh_offset = u32::try_from(out.len()).map_err(|_| "xlsx 文件过大")?;
        let comp_size = u32::try_from(entry.payload.len()).map_err(|_| "xlsx 条目过大")?;
        let name_len = u16::try_from(entry.name.len()).map_err(|_| "条目名过长")?;

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&comp_size.to_le_bytes());
        out.extend_from_slice(&entry.uncomp_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(entry.name);
        out.extend_from_slice(&entry.payload);

        cd_entries.push(CentralEntry {
            name: entry.name,
            method: entry.method,
            crc: entry.crc,
            comp_size,
            uncomp_size: entry.uncomp_size,
            lfh_offset,
        });
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| "xlsx 文件过大")?;
    for entry in &cd_entries {
        let name_len = entry.name.len() as u16;
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&entry.comp_size.to_le_bytes());
        out.extend_from_slice(&entry.uncomp_size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        out.extend_from_slice(&0u32.to_le_bytes()); // external attr
        out.extend_from_slice(&entry.lfh_offset.to_le_bytes());
        out.extend_from_slice(entry.name);
    }

    let cd_size = u32::try_from(out.len() - cd_offset as usize).map_err(|_| "xlsx 文件过大")?;
    let count = cd_entries.len() as u16;

    // End of central directory
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk num
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    Ok(out)
}

struct ZipEntryMeta {
    name: String,
    method: u16,
    crc: u32,
    comp_size: usize,
    uncomp_size: usize,
    lfh_offset: usize,
}

struct ZipArchive<'a> {
    bytes: &'a [u8],
    entries: Vec<ZipEntryMeta>,
}

impl<'a> ZipArchive<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, String> {
        if bytes.len() < 22 {
            return Err("无效的 xlsx 文件（文件过短）".into());
        }
        let min_pos = bytes.len().saturating_sub(22 + 65_535);
        let mut eocd_pos = None;
        for pos in (min_pos..=bytes.len() - 22).rev() {
            if read_u32(bytes, pos) == Some(0x0605_4b50) {
                let comment_len = read_u16(bytes, pos + 20).unwrap_or(0) as usize;
                if pos + 22 + comment_len == bytes.len() {
                    eocd_pos = Some(pos);
                    break;
                }
            }
        }
        let eocd_pos = eocd_pos.ok_or("无效的 xlsx 文件（缺少目录结束标记）")?;
        let total_entries = read_u16(bytes, eocd_pos + 10).ok_or("无效的 EOCD")? as usize;
        let cd_size = read_u32(bytes, eocd_pos + 12).ok_or("无效的 EOCD")? as usize;
        let cd_offset = read_u32(bytes, eocd_pos + 16).ok_or("无效的 EOCD")? as usize;
        let cd_end = cd_offset
            .checked_add(cd_size)
            .ok_or("无效的 ZIP 中央目录")?;
        if cd_end > eocd_pos {
            return Err("无效的 ZIP 中央目录范围".into());
        }

        let mut entries = Vec::with_capacity(total_entries);
        let mut cur = cd_offset;
        for _ in 0..total_entries {
            if cur + 46 > cd_end || read_u32(bytes, cur) != Some(0x0201_4b50) {
                return Err("损坏的 ZIP 中央目录项".into());
            }
            let method = read_u16(bytes, cur + 10).ok_or("无效的 ZIP 项")?;
            let crc = read_u32(bytes, cur + 16).ok_or("无效的 ZIP 项")?;
            let comp_size = read_u32(bytes, cur + 20).ok_or("无效的 ZIP 项")? as usize;
            let uncomp_size = read_u32(bytes, cur + 24).ok_or("无效的 ZIP 项")? as usize;
            let name_len = read_u16(bytes, cur + 28).ok_or("无效的 ZIP 项")? as usize;
            let extra_len = read_u16(bytes, cur + 30).ok_or("无效的 ZIP 项")? as usize;
            let comment_len = read_u16(bytes, cur + 32).ok_or("无效的 ZIP 项")? as usize;
            let lfh_offset = read_u32(bytes, cur + 42).ok_or("无效的 ZIP 项")? as usize;

            let name_start = cur + 46;
            let name_end = name_start.checked_add(name_len).ok_or("无效的条目名")?;
            let next = name_end
                .checked_add(extra_len)
                .and_then(|v| v.checked_add(comment_len))
                .ok_or("无效的条目偏移")?;
            if next > cd_end {
                return Err("ZIP 目录项越界".into());
            }
            let raw_name = std::str::from_utf8(&bytes[name_start..name_end])
                .map_err(|_| "无效的 ZIP 条目名编码")?;
            let name = raw_name.replace('\\', "/").trim_start_matches('/').to_owned();
            entries.push(ZipEntryMeta {
                name,
                method,
                crc,
                comp_size,
                uncomp_size,
                lfh_offset,
            });
            cur = next;
        }

        Ok(Self { bytes, entries })
    }

    fn read_entry(&self, target: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(meta) = self
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(target))
        else {
            return Ok(None);
        };
        if meta.uncomp_size > MAX_XML_BYTES {
            return Err("xlsx 条目超过大小限制".into());
        }
        let lfh = meta.lfh_offset;
        if lfh + 30 > self.bytes.len() || read_u32(self.bytes, lfh) != Some(0x0403_4b50) {
            return Err("损坏的 ZIP 本地文件头".into());
        }
        let name_len = read_u16(self.bytes, lfh + 26).ok_or("损坏的 LFH")? as usize;
        let extra_len = read_u16(self.bytes, lfh + 28).ok_or("损坏的 LFH")? as usize;
        let data_start = lfh
            .checked_add(30)
            .and_then(|v| v.checked_add(name_len))
            .and_then(|v| v.checked_add(extra_len))
            .ok_or("LFH 偏移溢出")?;
        let data_end = data_start
            .checked_add(meta.comp_size)
            .ok_or("ZIP 数据偏移溢出")?;
        if data_end > self.bytes.len() {
            return Err("ZIP 条目数据越界".into());
        }
        let compressed = &self.bytes[data_start..data_end];
        let raw = match meta.method {
            0 => compressed.to_vec(),
            8 => {
                let mut decoder = DeflateDecoder::new(compressed).take((MAX_XML_BYTES + 1) as u64);
                let mut out = Vec::with_capacity(meta.uncomp_size.min(MAX_XML_BYTES));
                decoder
                    .read_to_end(&mut out)
                    .map_err(|err| format!("解压 xlsx 条目失败 ({err})"))?;
                if out.len() > MAX_XML_BYTES {
                    return Err("xlsx 条目超过大小限制".into());
                }
                out
            }
            other => return Err(format!("不支持的 ZIP 压缩方式 ({other})")),
        };
        if crc32fast::hash(&raw) != meta.crc {
            return Err("xlsx 条目 CRC 校验失败".into());
        }
        Ok(Some(raw))
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

enum XmlToken<'a> {
    Start {
        name: &'a str,
        attrs: &'a str,
        self_closing: bool,
    },
    End(&'a str),
    Text(&'a str),
}

struct XmlScanner<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn next_token(&mut self) -> Option<XmlToken<'a>> {
        while self.pos < self.src.len() {
            let rest = &self.src[self.pos..];
            if let Some(after_lt) = rest.strip_prefix('<') {
                if let Some(after_comment) = after_lt.strip_prefix("!--") {
                    if let Some(end) = after_comment.find("-->") {
                        self.pos += 4 + end + 3;
                        continue;
                    }
                    self.pos = self.src.len();
                    return None;
                }
                if let Some(after_cdata) = after_lt.strip_prefix("![CDATA[") {
                    if let Some(end) = after_cdata.find("]]>") {
                        let text = &after_cdata[..end];
                        self.pos += 9 + end + 3;
                        return Some(XmlToken::Text(text));
                    }
                    self.pos = self.src.len();
                    return None;
                }
                if after_lt.starts_with('?') || after_lt.starts_with('!') {
                    if let Some(end) = find_tag_end(rest) {
                        self.pos += end + 1;
                        continue;
                    }
                    self.pos = self.src.len();
                    return None;
                }
                let end = find_tag_end(rest)?;
                let inner = rest[1..end].trim();
                self.pos += end + 1;
                if let Some(closing) = inner.strip_prefix('/') {
                    let name = local_name(closing.trim());
                    return Some(XmlToken::End(name));
                }
                let (body, self_closing) = match inner.strip_suffix('/') {
                    Some(stripped) => (stripped.trim_end(), true),
                    None => (inner, false),
                };
                let split = body
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(body.len());
                let name = local_name(&body[..split]);
                let attrs = body[split..].trim();
                return Some(XmlToken::Start {
                    name,
                    attrs,
                    self_closing,
                });
            } else {
                let next_lt = rest.find('<').unwrap_or(rest.len());
                let text = &rest[..next_lt];
                self.pos += next_lt;
                return Some(XmlToken::Text(text));
            }
        }
        None
    }
}

fn find_tag_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

fn local_name(tag: &str) -> &str {
    tag.rsplit(':').next().unwrap_or(tag)
}

fn attr_value<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let name = local_name(rest[..eq].trim());
        rest = rest[eq + 1..].trim_start();
        let quote = rest.as_bytes().first().copied()?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        rest = &rest[1..];
        let close = rest.find(quote as char)?;
        let val = &rest[..close];
        rest = &rest[close + 1..];
        if name == key {
            return Some(val);
        }
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[..semi];
            rest = &rest[semi + 1..];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                num if num.starts_with("#x") || num.starts_with("#X") => {
                    if let Some(ch) = u32::from_str_radix(&num[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                    {
                        out.push(ch);
                    }
                }
                num if num.starts_with('#') => {
                    if let Some(ch) = num[1..].parse::<u32>().ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                }
                other => {
                    out.push('&');
                    out.push_str(other);
                    out.push(';');
                }
            }
        } else {
            out.push('&');
            break;
        }
    }
    out.push_str(rest);
    out
}

fn find_rel_target(rels_xml: &str, type_suffix: &str) -> Option<String> {
    let mut scanner = XmlScanner::new(rels_xml);
    while let Some(token) = scanner.next_token() {
        if let XmlToken::Start { name, attrs, .. } = token {
            if name == "Relationship" {
                let rel_type = attr_value(attrs, "Type").unwrap_or("");
                if rel_type.ends_with(type_suffix) {
                    if let Some(target) = attr_value(attrs, "Target") {
                        let cleaned = target.replace('\\', "/");
                        if let Some(abs) = cleaned.strip_prefix('/') {
                            return Some(abs.to_owned());
                        }
                        if cleaned.starts_with("xl/") {
                            return Some(cleaned);
                        }
                        return Some(format!("xl/{cleaned}"));
                    }
                }
            }
        }
    }
    None
}

fn parse_shared_strings(xml: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut scanner = XmlScanner::new(xml);
    let mut in_si = false;
    let mut in_t = false;
    let mut buf = String::new();

    while let Some(token) = scanner.next_token() {
        match token {
            XmlToken::Start {
                name, self_closing, ..
            } => match name {
                "si" => {
                    in_si = !self_closing;
                    buf.clear();
                    if self_closing {
                        strings.push(String::new());
                    }
                }
                "t" if in_si && !self_closing => {
                    in_t = true;
                }
                _ => {}
            },
            XmlToken::End(name) => match name {
                "t" => in_t = false,
                "si" => {
                    if in_si {
                        strings.push(std::mem::take(&mut buf));
                    }
                    in_si = false;
                    in_t = false;
                }
                _ => {}
            },
            XmlToken::Text(text) if in_si && in_t => {
                buf.push_str(&unescape_xml(text));
            }
            _ => {}
        }
    }
    strings
}

fn col_index_from_ref(cell_ref: &str) -> Option<usize> {
    let mut col = 0usize;
    let mut seen = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            seen = true;
            col = col * 26 + usize::from(b.to_ascii_uppercase() - b'A' + 1);
        } else {
            break;
        }
    }
    if seen {
        Some(col - 1)
    } else {
        None
    }
}

fn parse_sheet_rows(xml: &str, shared_strings: &[String]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut scanner = XmlScanner::new(xml);

    let mut in_row = false;
    let mut cells: [Option<String>; 6] = Default::default();
    let mut next_col = 0usize;

    let mut in_cell = false;
    let mut cell_col = None;
    let mut cell_type = String::new();
    let mut in_v = false;
    let mut in_is = false;
    let mut in_t = false;
    let mut cell_buf = String::new();

    while let Some(token) = scanner.next_token() {
        match token {
            XmlToken::Start {
                name,
                attrs,
                self_closing,
            } => match name {
                "row" => {
                    if !self_closing {
                        in_row = true;
                        cells = Default::default();
                        next_col = 0;
                    }
                }
                "c" if in_row => {
                    let col = attr_value(attrs, "r")
                        .and_then(col_index_from_ref)
                        .unwrap_or(next_col);
                    next_col = col + 1;
                    if !self_closing {
                        in_cell = true;
                        cell_col = Some(col);
                        cell_type.clear();
                        if let Some(t) = attr_value(attrs, "t") {
                            cell_type.push_str(t);
                        }
                        in_v = false;
                        in_is = false;
                        in_t = false;
                        cell_buf.clear();
                    }
                }
                "v" if in_cell && !self_closing => in_v = true,
                "is" if in_cell && !self_closing => in_is = true,
                "t" if in_cell && in_is && !self_closing => in_t = true,
                _ => {}
            },
            XmlToken::End(name) => match name {
                "v" => in_v = false,
                "t" => in_t = false,
                "is" => {
                    in_is = false;
                    in_t = false;
                }
                "c" => {
                    if in_cell {
                        if let Some(col) = cell_col.filter(|&c| c < 6) {
                            let val = if cell_type == "s" {
                                cell_buf
                                    .trim()
                                    .parse::<usize>()
                                    .ok()
                                    .and_then(|idx| shared_strings.get(idx))
                                    .cloned()
                            } else if !cell_buf.is_empty() {
                                Some(std::mem::take(&mut cell_buf))
                            } else {
                                None
                            };
                            cells[col] = val;
                        }
                    }
                    in_cell = false;
                    cell_col = None;
                    in_v = false;
                    in_is = false;
                    in_t = false;
                    cell_buf.clear();
                }
                "row" => {
                    if in_row {
                        if let Some(row) = build_row(&cells) {
                            rows.push(row);
                        }
                    }
                    in_row = false;
                    in_cell = false;
                }
                _ => {}
            },
            XmlToken::Text(text) if in_cell && (in_v || (in_is && in_t)) => {
                cell_buf.push_str(&unescape_xml(text));
            }
            _ => {}
        }
    }

    rows
}

fn build_row(cells: &[Option<String>; 6]) -> Option<Row> {
    let raw_time = cells[0].as_deref()?.trim();
    let stamp = raw_time
        .parse::<f64>()
        .ok()
        .and_then(excel_serial_to_stamp)
        .or_else(|| parse_stamp_str(raw_time))?;

    let mem_percent = cells[1]
        .as_deref()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let up_bps = parse_u64_cell(cells[2].as_deref());
    let down_bps = parse_u64_cell(cells[3].as_deref());
    let cpu_c = cells[4]
        .as_deref()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let gpu_c = cells[5]
        .as_deref()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());

    Some(Row {
        stamp,
        mem_percent,
        up_bps,
        down_bps,
        cpu_c,
        gpu_c,
    })
}

fn parse_u64_cell(cell: Option<&str>) -> u64 {
    let Some(raw) = cell.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if let Ok(n) = raw.parse::<u64>() {
        return n;
    }
    raw.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| {
            let rounded = v.round();
            if rounded >= u64::MAX as f64 {
                u64::MAX
            } else {
                rounded as u64
            }
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excel_serial_matches_known_dates_and_all_seconds_round_trip() {
        assert_eq!(
            stamp_to_excel_serial(Stamp {
                year: 1900,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }),
            Some(1.0)
        );
        assert_eq!(
            stamp_to_excel_serial(Stamp {
                year: 1900,
                month: 2,
                day: 28,
                hour: 0,
                minute: 0,
                second: 0,
            }),
            Some(59.0)
        );
        assert_eq!(
            stamp_to_excel_serial(Stamp {
                year: 1900,
                month: 3,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }),
            Some(61.0)
        );
        assert_eq!(
            stamp_to_excel_serial(Stamp {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }),
            Some(25_569.0)
        );
        assert_eq!(
            stamp_to_excel_serial(Stamp {
                year: 2026,
                month: 12,
                day: 28,
                hour: 12,
                minute: 0,
                second: 0,
            }),
            Some(46_384.5)
        );
        assert_eq!(excel_serial_to_stamp(60.0), None);

        for total_sec in 0..86_400u32 {
            let stamp = Stamp {
                year: 2026,
                month: 12,
                day: 28,
                hour: total_sec / 3600,
                minute: (total_sec % 3600) / 60,
                second: total_sec % 60,
            };
            let serial = stamp_to_excel_serial(stamp).unwrap();
            let parsed = excel_serial_to_stamp(serial).unwrap();
            assert_eq!(parsed, stamp, "mismatch at sec {total_sec}");
        }
    }

    #[test]
    fn xlsx_round_trip_and_column_width_metadata() {
        let rows = vec![
            Row {
                stamp: Stamp {
                    year: 2026,
                    month: 12,
                    day: 28,
                    hour: 0,
                    minute: 0,
                    second: 41,
                },
                mem_percent: Some(74.8),
                up_bps: 1071,
                down_bps: 31_382,
                cpu_c: Some(78.2),
                gpu_c: Some(52.0),
            },
            Row {
                stamp: Stamp {
                    year: 2026,
                    month: 12,
                    day: 28,
                    hour: 23,
                    minute: 59,
                    second: 59,
                },
                mem_percent: Some(-0.04),
                up_bps: 0,
                down_bps: 1_250_000_000,
                cpu_c: None,
                gpu_c: Some(41.5),
            },
            Row {
                stamp: Stamp {
                    year: 2026,
                    month: 12,
                    day: 28,
                    hour: 15,
                    minute: 30,
                    second: 5,
                },
                mem_percent: None,
                up_bps: 512,
                down_bps: 1024,
                cpu_c: Some(60.0),
                gpu_c: None,
            },
        ];

        let bytes = write_rows(&rows).unwrap();
        let zip = ZipArchive::parse(&bytes).unwrap();
        let sheet_xml =
            String::from_utf8(zip.read_entry("xl/worksheets/sheet1.xml").unwrap().unwrap())
                .unwrap();
        assert!(sheet_xml.contains(r#"<col min="1" max="1" width="24" customWidth="1"/>"#));
        assert!(sheet_xml.contains(r#"<dimension ref="A1:F4"/>"#));
        assert!(!sheet_xml.contains("-0.0"));

        let styles_xml =
            String::from_utf8(zip.read_entry("xl/styles.xml").unwrap().unwrap()).unwrap();
        assert!(styles_xml.contains(r#"formatCode="yyyy-mm-dd hh:mm:ss""#));

        let parsed = read_rows(&bytes).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], rows[0]);
        assert_eq!(parsed[1].mem_percent, Some(0.0));
        assert_eq!(parsed[1].up_bps, 0);
        assert_eq!(parsed[1].down_bps, 1_250_000_000);
        assert_eq!(parsed[1].cpu_c, None);
        assert_eq!(parsed[1].gpu_c, Some(41.5));
        assert_eq!(parsed[2], rows[2]);
    }

    #[test]
    fn parses_resaved_xml_variants() {
        let sst = r#"<?xml version="1.0" encoding="UTF-8"?>
            <sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
              <si><t>时间</t></si>
              <si><r><t>2026/12/28 </t></r><r><t>08:09:10</t></r></si>
            </sst>"#;
        let sheet = r#"<?xml version="1.0" encoding="UTF-8"?>
            <x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
              <x:sheetData>
                <x:row r='1'><x:c r='A1' t='s'><x:v>0</x:v></x:c></x:row>
                <x:row r='2'>
                  <x:c r='A2' t='s'><x:v>1</x:v></x:c>
                  <x:c r='B2'><x:v>50.5</x:v></x:c>
                  <x:c r='C2'><x:v>100</x:v></x:c>
                  <x:c r='D2'><x:v>200.4</x:v></x:c>
                  <x:c r='E2'/>
                  <x:c r='F2'><x:v>42.1</x:v></x:c>
                </x:row>
                <x:row r='3'>
                  <x:c r='A3' t='inlineStr'><x:is><x:t>2026-12-28 08:10:11</x:t></x:is></x:c>
                  <x:c r='B3'><x:v>51.0</x:v></x:c>
                  <x:c r='C3'><x:v>10</x:v></x:c>
                  <x:c r='D3'><x:v>20</x:v></x:c>
                </x:row>
              </x:sheetData>
            </x:worksheet>"#;

        let shared = parse_shared_strings(sst);
        let parsed = parse_sheet_rows(sheet, &shared);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0],
            Row {
                stamp: Stamp {
                    year: 2026,
                    month: 12,
                    day: 28,
                    hour: 8,
                    minute: 9,
                    second: 10,
                },
                mem_percent: Some(50.5),
                up_bps: 100,
                down_bps: 200,
                cpu_c: None,
                gpu_c: Some(42.1),
            }
        );
        assert_eq!(
            parsed[1].stamp,
            Stamp {
                year: 2026,
                month: 12,
                day: 28,
                hour: 8,
                minute: 10,
                second: 11,
            }
        );
        assert_eq!(parsed[1].cpu_c, None);
        assert_eq!(parsed[1].gpu_c, None);
    }
}
