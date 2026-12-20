use anyhow::{Context, Result};
use flate2::read::DeflateDecoder;
use quick_xml::Reader;
use quick_xml::events::Event;
use sch_core::DocLine;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use zip::ZipArchive;

pub mod markdown_scan;
pub mod mentions;
pub mod scripts;
pub mod sections;
pub mod segment;
pub mod tokens;

/// Extract unified line-coordinate document lines across MD, Org, PDF, DOCX, PPTX, XLSX, HWPX, and HWP (OLE2).
pub fn extract_document(path: &Path) -> Result<Vec<DocLine>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" => extract_markdown(&std::fs::read_to_string(path)?),
        "org" => extract_org(&std::fs::read_to_string(path)?),
        "pdf" => extract_pdf(path),
        "docx" => extract_docx(path),
        "pptx" => extract_pptx(path),
        "xlsx" => extract_xlsx(path),
        "hwpx" => extract_hwpx(path),
        "hwp" => extract_hwp_ole2(path),
        _ => extract_plain(&std::fs::read_to_string(path)?),
    }
}

pub fn extract_plain(text: &str) -> Result<Vec<DocLine>> {
    Ok(text
        .lines()
        .enumerate()
        .map(|(i, l)| DocLine {
            line_no: i as u32 + 1,
            page_or_sheet: "text".into(),
            section_path: String::new(),
            text: l.to_string(),
        })
        .collect())
}

pub fn extract_markdown(text: &str) -> Result<Vec<DocLine>> {
    let lines: Vec<&str> = text.lines().collect();
    let kinds = markdown_scan::classify_markdown(&lines);
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if let markdown_scan::LineKind::Heading { level, title } = &kinds[i] {
            while stack.last().is_some_and(|(l, _)| l >= level) {
                stack.pop();
            }
            stack.push((*level, title.clone()));
        }
        let section = stack
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" > ");
        out.push(DocLine {
            line_no: i as u32 + 1,
            page_or_sheet: "markdown".into(),
            section_path: section,
            text: line.to_string(),
        });
    }
    Ok(out)
}

pub fn extract_org(text: &str) -> Result<Vec<DocLine>> {
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('*') && trimmed.contains(' ') {
            let level = trimmed.chars().take_while(|&c| c == '*').count();
            let title = trimmed[level..].trim().to_string();
            while stack.last().is_some_and(|(l, _)| *l >= level) {
                stack.pop();
            }
            if !title.is_empty() {
                stack.push((level, title));
            }
        }
        let section = stack
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" / ");
        out.push(DocLine {
            line_no: i as u32 + 1,
            page_or_sheet: "org".into(),
            section_path: section,
            text: line.to_string(),
        });
    }
    Ok(out)
}

pub fn extract_pdf(path: &Path) -> Result<Vec<DocLine>> {
    let doc = lopdf::Document::load(path)
        .with_context(|| format!("failed to load PDF {}", path.display()))?;
    let pages = doc.get_pages();
    let mut out = Vec::new();
    let mut line_no = 1u32;
    for page_num in pages.keys() {
        let text = doc.extract_text(&[*page_num]).unwrap_or_default();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            out.push(DocLine {
                line_no,
                page_or_sheet: format!("page-{page_num}"),
                section_path: format!("Page {page_num}"),
                text: trimmed.to_string(),
            });
            line_no += 1;
        }
    }
    Ok(out)
}

fn natural_num_key(name: &str) -> (usize, String) {
    let digits: String = name.chars().filter(|c| c.is_ascii_digit()).collect();
    let num = digits.parse::<usize>().unwrap_or(0);
    (num, name.to_string())
}

fn extract_xml_text_nodes(
    xml: &str,
    text_tags: &[&str],
    break_tags: &[&str],
    keep_empty: bool,
) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if text_tags.iter().any(|&t| t == name) {
                    in_text = true;
                }
            }
            Ok(Event::Text(e)) => {
                if in_text && let Ok(t) = e.unescape() {
                    current.push_str(&t);
                }
            }
            Ok(Event::CData(e)) => {
                if in_text {
                    current.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(ref e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if text_tags.iter().any(|&t| t == name) {
                    in_text = false;
                }
                if break_tags.iter().any(|&t| t == name) {
                    let trimmed = current.trim().to_string();
                    if keep_empty || !trimmed.is_empty() {
                        lines.push(trimmed);
                    }
                    current.clear();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    let tail = current.trim().to_string();
    if !tail.is_empty() {
        lines.push(tail);
    }
    lines
}

pub fn extract_docx(path: &Path) -> Result<Vec<DocLine>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut xml = String::new();
    archive
        .by_name("word/document.xml")?
        .read_to_string(&mut xml)?;
    let paras = extract_xml_text_nodes(&xml, &["t"], &["p"], false);
    Ok(paras
        .into_iter()
        .enumerate()
        .map(|(i, t)| DocLine {
            line_no: i as u32 + 1,
            page_or_sheet: "docx".into(),
            section_path: "document".into(),
            text: t,
        })
        .collect())
}

pub fn extract_pptx(path: &Path) -> Result<Vec<DocLine>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut slide_names: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"))
        .collect();
    slide_names.sort_by_key(|n| natural_num_key(n));

    let mut out = Vec::new();
    let mut line_no = 1u32;
    for (idx, name) in slide_names.iter().enumerate() {
        let mut xml = String::new();
        archive.by_name(name)?.read_to_string(&mut xml)?;
        for para in extract_xml_text_nodes(&xml, &["t"], &["p"], false) {
            out.push(DocLine {
                line_no,
                page_or_sheet: format!("slide-{}", idx + 1),
                section_path: format!("Slide {}", idx + 1),
                text: para,
            });
            line_no += 1;
        }
    }
    Ok(out)
}

pub fn extract_xlsx(path: &Path) -> Result<Vec<DocLine>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;

    // Parse sharedStrings.xml preserving empty <si> entries so numeric indices never shift
    let mut shared_strings = Vec::new();
    if let Ok(mut ss_entry) = archive.by_name("xl/sharedStrings.xml") {
        let mut xml = String::new();
        ss_entry.read_to_string(&mut xml)?;
        shared_strings = extract_xml_text_nodes(&xml, &["t"], &["si"], true);
    }

    let mut sheet_names: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
        .collect();
    sheet_names.sort_by_key(|n| natural_num_key(n));

    let mut out = Vec::new();
    let mut line_no = 1u32;
    for (idx, name) in sheet_names.iter().enumerate() {
        let mut xml = String::new();
        archive.by_name(name)?.read_to_string(&mut xml)?;
        let mut reader = Reader::from_str(&xml);
        let mut row_cells: Vec<String> = Vec::new();
        let mut cur_val = String::new();
        let mut is_shared = false;
        let mut in_v = false;

        loop {
            match reader.read_event() {
                Ok(Event::Start(ref e)) => {
                    let local = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                    if local == "c" {
                        is_shared = e
                            .attributes()
                            .flatten()
                            .any(|a| a.key.as_ref() == b"t" && a.value.as_ref() == b"s");
                    } else if local == "v" || local == "t" {
                        in_v = true;
                        cur_val.clear();
                    }
                }
                Ok(Event::Text(e)) if in_v => {
                    if let Ok(t) = e.unescape() {
                        cur_val.push_str(&t);
                    }
                }
                Ok(Event::End(ref e)) => {
                    let local = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                    if local == "v" || local == "t" {
                        in_v = false;
                        let cell_text = if is_shared {
                            cur_val
                                .trim()
                                .parse::<usize>()
                                .ok()
                                .and_then(|i| shared_strings.get(i))
                                .cloned()
                                .unwrap_or_else(|| cur_val.clone())
                        } else {
                            cur_val.clone()
                        };
                        if !cell_text.trim().is_empty() {
                            row_cells.push(cell_text.trim().to_string());
                        }
                    } else if local == "row" && !row_cells.is_empty() {
                        out.push(DocLine {
                            line_no,
                            page_or_sheet: format!("sheet-{}", idx + 1),
                            section_path: format!("Sheet {}", idx + 1),
                            text: row_cells.join("\t"),
                        });
                        row_cells.clear();
                        line_no += 1;
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }
    Ok(out)
}

pub fn extract_hwpx(path: &Path) -> Result<Vec<DocLine>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut sections: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .filter(|n| n.starts_with("Contents/section") && n.ends_with(".xml"))
        .collect();
    sections.sort_by_key(|n| natural_num_key(n));

    let mut out = Vec::new();
    let mut line_no = 1u32;
    for (idx, name) in sections.iter().enumerate() {
        let mut xml = String::new();
        archive.by_name(name)?.read_to_string(&mut xml)?;
        for para in extract_xml_text_nodes(&xml, &["t"], &["p"], false) {
            out.push(DocLine {
                line_no,
                page_or_sheet: format!("section-{idx}"),
                section_path: format!("Section {}", idx + 1),
                text: para,
            });
            line_no += 1;
        }
    }
    Ok(out)
}

/// Pure-Rust HWP 5.x (OLE2 Compound File Binary) BodyText/Section* extractor.
/// Parses HWP record headers (TagID=67 HWPTAG_PARA_TEXT) in UTF-16LE, decompressing raw deflate if Flag bit 0 is set.
pub fn extract_hwp_ole2(path: &Path) -> Result<Vec<DocLine>> {
    let bytes = std::fs::read(path)?;
    extract_hwp_ole2_from_bytes(&bytes)
}

pub fn extract_hwp_ole2_from_bytes(bytes: &[u8]) -> Result<Vec<DocLine>> {
    let cursor = Cursor::new(bytes);
    let mut comp = cfb::CompoundFile::open(cursor).context("failed to open HWP OLE2 container")?;

    // Check FileHeader bit 0 (compressed)
    let mut compressed = false;
    if let Ok(mut hdr) = comp.open_stream("/FileHeader") {
        let mut buf = Vec::new();
        hdr.read_to_end(&mut buf)?;
        if buf.len() >= 40 {
            let flags = u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]);
            compressed = (flags & 0x01) != 0;
        }
    }

    let mut section_paths: Vec<String> = comp
        .walk()
        .filter(|e| e.is_stream())
        .map(|e| e.path().to_string_lossy().to_string())
        .filter(|p| p.contains("BodyText/Section"))
        .collect();
    section_paths.sort();

    let mut out = Vec::new();
    let mut line_no = 1u32;
    for (idx, sec_path) in section_paths.iter().enumerate() {
        let mut raw = Vec::new();
        comp.open_stream(sec_path)?.read_to_end(&mut raw)?;
        let data = if compressed {
            let mut decoder = DeflateDecoder::new(&raw[..]);
            let mut decompressed = Vec::new();
            decoder.read_to_end(&mut decompressed).unwrap_or(0);
            decompressed
        } else {
            raw
        };

        for para in parse_hwp_para_text_records(&data) {
            out.push(DocLine {
                line_no,
                page_or_sheet: format!("section-{idx}"),
                section_path: format!("Section {}", idx + 1),
                text: para,
            });
            line_no += 1;
        }
    }
    Ok(out)
}

fn parse_hwp_para_text_records(data: &[u8]) -> Vec<String> {
    const HWPTAG_PARA_TEXT: u32 = 67;
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let header = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        pos += 4;
        let tag_id = header & 0x3FF;
        let mut size = ((header >> 20) & 0xFFF) as usize;
        if size == 0xFFF {
            if pos + 4 > data.len() {
                break;
            }
            size = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                as usize;
            pos += 4;
        }
        if pos + size > data.len() {
            break;
        }
        if tag_id == HWPTAG_PARA_TEXT {
            let payload = &data[pos..pos + size];
            let text = decode_hwp_utf16_para(payload);
            if !text.is_empty() {
                out.push(text);
            }
        }
        pos += size;
    }
    out
}

fn decode_hwp_utf16_para(payload: &[u8]) -> String {
    let mut units = Vec::with_capacity(payload.len() / 2);
    let mut i = 0usize;
    while i + 1 < payload.len() {
        let ch = u16::from_le_bytes([payload[i], payload[i + 1]]);
        i += 2;
        match ch {
            // HWP extended control chars occupy 8 UTF-16 code units total (1 + 7 extra)
            1..=3 | 11..=12 | 14..=23 => {
                i = i.saturating_add(14);
            }
            // Inline control chars
            0 | 4..=9 | 10 | 13 | 24..=31 => {
                if ch == 9 || ch == 10 || ch == 13 {
                    units.push(b' ' as u16);
                }
            }
            _ => units.push(ch),
        }
    }
    String::from_utf16_lossy(&units).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn extracts_markdown_and_org_sections() {
        let md = "# Intro\nHello world\n## Details\nLine 2\n";
        let lines = extract_markdown(md).unwrap();
        assert_eq!(lines[3].section_path, "Intro > Details");

        let org = "* Architecture\n** SQLite\nWAL mode\n";
        let olines = extract_org(org).unwrap();
        assert_eq!(olines[2].section_path, "Architecture / SQLite");
    }

    #[test]
    fn extracts_docx_pptx_xlsx_hwpx_in_process() {
        let dir = tempfile::tempdir().unwrap();

        // DOCX
        let docx = dir.path().join("test.docx");
        {
            let mut z = zip::ZipWriter::new(File::create(&docx).unwrap());
            z.start_file("word/document.xml", SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"<w:document><w:body><w:p><w:r><w:t>Hello DOCX</w:t></w:r></w:p></w:body></w:document>")
                .unwrap();
            z.finish().unwrap();
        }
        assert_eq!(extract_docx(&docx).unwrap()[0].text, "Hello DOCX");

        // HWPX
        let hwpx = dir.path().join("test.hwpx");
        {
            let mut z = zip::ZipWriter::new(File::create(&hwpx).unwrap());
            z.start_file("Contents/section0.xml", SimpleFileOptions::default())
                .unwrap();
            z.write_all(
                "<hs:sec><hp:p><hp:run><hp:t>HWPX 테스트</hp:t></hp:run></hp:p></hs:sec>"
                    .as_bytes(),
            )
            .unwrap();
            z.finish().unwrap();
        }
        assert_eq!(extract_hwpx(&hwpx).unwrap()[0].text, "HWPX 테스트");
    }

    #[test]
    fn extracts_hwp_ole2_para_text() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut comp = cfb::CompoundFile::create(&mut cursor).unwrap();
            comp.create_storage("/BodyText").unwrap();
            let mut hdr = comp.create_stream("/FileHeader").unwrap();
            hdr.write_all(&[0u8; 40]).unwrap();

            let mut sec = comp.create_stream("/BodyText/Section0").unwrap();
            let utf16: Vec<u8> = "한글 HWP 본문"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            let header: u32 = 67 | ((utf16.len() as u32) << 20);
            sec.write_all(&header.to_le_bytes()).unwrap();
            sec.write_all(&utf16).unwrap();
        }
        let lines = extract_hwp_ole2_from_bytes(&cursor.into_inner()).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "한글 HWP 본문");
    }
}
