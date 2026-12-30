//! A Word file made fit to leave our systems: without our metadata, but with what the guest themselves put into a file that came from them.
use crate::pdf::search_bytes;
use crate::shared::{AddAll as _, GatherExt as _};
use quick_xml::events::Event;
use std::collections::BTreeSet;
use std::io::{Cursor, Read as _, Write as _};

/// All parts of one file together, unpacked.
const UNPACKED_BYTES_MAX: u64 = 512 << 20;
/// Properties taken out unless they are the guest's. Title and subject stay: they are written for the reader.
const PROPERTIES: [&str; 11] = [
    "creator", "lastModifiedBy", "description", "keywords", "Application", "AppVersion", "Company", "Manager", "Template", "HyperlinkBase", "property",
];
/// A tool of ours.
const OUR_TOOL: &str = "python-docx";
/// Elements whose text the reader sees.
const VISIBLE: [&str; 2] = ["t", "delText"];

type Parts = Vec<(String, Vec<u8>)>;

/// What stands in the files a guest sent: whole property elements, authors of comments and tracked changes, embedded files.
pub struct Theirs {
    our_names: [String; 2],
    properties: BTreeSet<String>,
    authors: BTreeSet<String>,
    embedded: BTreeSet<Vec<u8>>,
}

impl Theirs {
    /// Nothing yet. `agent_name` is what our agent calls itself to the guest, or empty: it stays ours in files that the guest sends back.
    pub fn new(agent_name: &str) -> Self {
        Self { our_names: [OUR_TOOL.to_owned(), agent_name.to_owned()], properties: BTreeSet::new(), authors: BTreeSet::new(), embedded: BTreeSet::new() }
    }

    /// Adds what the guest's file `bytes` holds; one that is no readable .docx adds nothing. Unpacks the whole file.
    pub fn learn(&mut self, bytes: &[u8]) {
        for (name, data) in parts(bytes).unwrap_or_default() {
            if let Some(xml) = text(&name, &data).ok().flatten() {
                let is_theirs = |text: &String| !self.our_names.iter().any(|name| !name.is_empty() && text.contains(name));
                if is_properties(&name) {
                    let found = elements(xml, &PROPERTIES).unwrap_or_default();
                    self.properties.add_all(found.into_iter().map(|at| xml[at].to_owned()).filter(is_theirs));
                }
                self.authors.add_all(authors(xml).unwrap_or_default().into_iter().filter(is_theirs));
            }
            if is_embedded(&name) {
                self.embedded.insert(data);
            }
        }
    }
}

/// The .docx `bytes` without author, last editor, software, description, keywords, company and custom properties, except those in `theirs`.
/// An error when it is no readable .docx, when somebody not in `theirs` is the author of a comment or tracked change, when it embeds a file not in `theirs`,
/// or when one of `ours` (compared without case) stands anywhere but in the text that the reader sees, which the sender must check.
/// Takes well under 1 s of one core for 10 MB; memory about 2 times the unpacked file.
pub fn cleaned(bytes: &[u8], ours: &[String], theirs: &Theirs) -> Result<Vec<u8>, String> {
    let ours: Vec<Vec<u8>> = ours.iter().map(|word| word.to_lowercase().into_bytes()).gather();
    let mut parts = parts(bytes)?;
    if !parts.iter().any(|(name, _)| name == "[Content_Types].xml") {
        return Err("is not a readable .docx: it has no list of its parts".to_owned());
    }
    for (name, data) in &mut parts {
        if is_embedded(name) && !theirs.embedded.contains(data) {
            return Err(format!("holds an embedded file ({name}); take it out"));
        }
        search_bytes(name.as_bytes(), &ours)?;
        if let Some(xml) = text(name, data)? {
            if let Some(author) = authors(xml)?.into_iter().find(|author| !theirs.authors.contains(author)) {
                return Err(format!(
                    "holds a comment or tracked change by {author:?} ({name}), who is not known as the author in a file from this guest; remove such comments and accept or reject the changes"
                ));
            }
            search_bytes(without(xml, elements(xml, &VISIBLE)?).as_bytes(), &ours)?;
            if is_properties(name) {
                let ours = elements(xml, &PROPERTIES)?.into_iter().filter(|at| !theirs.properties.contains(&xml[at.clone()])).gather();
                *data = without(xml, ours).into_bytes();
            }
        } else {
            search_bytes(data, &ours)?;
        }
    }
    write(&parts).map_err(|e| format!("could not be written without its metadata: {e}"))
}

fn is_properties(name: &str) -> bool {
    name.ends_with(".psmdcp") || name.starts_with("docProps/")
}

fn is_embedded(name: &str) -> bool {
    name.contains("/embeddings/")
}

fn parts(bytes: &[u8]) -> Result<Parts, String> {
    let unreadable = |e: &dyn std::fmt::Display| format!("is not a readable .docx: {e}");
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| unreadable(&e))?;
    let (mut parts, mut left) = (Vec::new(), UNPACKED_BYTES_MAX);
    for i in 0..zip.len() {
        let part = zip.by_index(i).map_err(|e| unreadable(&e))?;
        if part.is_dir() {
            continue;
        }
        let (name, mut data) = (part.name().map_err(|e| unreadable(&e))?.into_owned(), Vec::new());
        left -= part.take(left).read_to_end(&mut data).map_err(|e| unreadable(&e))? as u64;
        if left == 0 {
            return Err(format!("unpacks to over {} MiB", UNPACKED_BYTES_MAX >> 20));
        }
        parts.push((name, data));
    }
    Ok(parts)
}

/// Fresh entries: no dates, accounts or notes of the old ones.
fn write(parts: &Parts) -> zip::result::ZipResult<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).last_modified_time(zip::DateTime::default());
    for (name, data) in parts {
        zip.start_file(name.as_str(), options)?;
        zip.write_all(data)?;
    }
    Ok(zip.finish()?.into_inner())
}

/// The text of an XML part; `None` for other parts, such as pictures.
fn text<'a>(name: &str, data: &'a [u8]) -> Result<Option<&'a str>, String> {
    if ![".xml", ".rels", ".psmdcp"].iter().any(|end| name.to_ascii_lowercase().ends_with(end)) {
        return Ok(None);
    }
    std::str::from_utf8(data).map(Some).map_err(|_| format!("holds {name}, which is not UTF-8 and cannot be searched"))
}

/// `xml` without the ranges `cut`, which are in order.
fn without(xml: &str, cut: Vec<std::ops::Range<usize>>) -> String {
    let (mut left, mut from) = (String::with_capacity(xml.len()), 0);
    for at in cut {
        left.push_str(&xml[from..at.start]);
        from = at.end;
    }
    left + &xml[from..]
}

/// Where the elements with one of the local `names` stand in `xml`, in order.
fn elements(xml: &str, names: &[&str]) -> Result<Vec<std::ops::Range<usize>>, String> {
    let bad = |e: quick_xml::Error| format!("holds a part that is no valid XML: {e}");
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut found = Vec::new();
    loop {
        let from = reader.buffer_position() as usize;
        match reader.read_event().map_err(bad)? {
            Event::Start(tag) if names.contains(&tag.local_name().as_ref()) => {
                reader.read_to_end(tag.name()).map_err(bad)?;
                found.push(from..reader.buffer_position() as usize);
            }
            Event::Eof => return Ok(found),
            _ => (),
        }
    }
}

/// The authors named by comments, tracked changes and the list of people.
fn authors(xml: &str) -> Result<BTreeSet<String>, String> {
    let mut found = BTreeSet::new();
    if !xml.contains("author") {
        return Ok(found);
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    loop {
        match reader.read_event().map_err(|e| format!("holds a part that is no valid XML: {e}"))? {
            Event::Start(tag) | Event::Empty(tag) => {
                for attribute in tag.attributes() {
                    let attribute = attribute.map_err(|e| format!("holds a part that is no valid XML: {e}"))?;
                    if attribute.key.local_name().as_ref() == "author" {
                        found.insert(attribute.value.into_owned());
                    }
                }
            }
            Event::Eof => return Ok(found),
            _ => (),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const TEXT: &str = "<w:document><w:t>once upon a time</w:t></w:document>";

    /// A .docx by `author` with `body` as its text part and `more` parts.
    pub fn docx(author: &str, body: &str, more: &[(&str, &str)]) -> Vec<u8> {
        let core = format!(
            "<?xml version=\"1.0\"?><cp:coreProperties><dc:title>A book</dc:title><dc:creator>{author}</dc:creator><cp:lastModifiedBy/><dc:description>generated by python-docx</dc:description></cp:coreProperties>"
        );
        let app = format!("<Properties><Application>{author}'s Word</Application><Pages>3</Pages></Properties>");
        let mut parts = vec![("[Content_Types].xml", "<Types/>"), ("docProps/core.xml", &core), ("docProps/app.xml", &app), ("word/document.xml", body)];
        parts.add_all(more);
        let parts = parts.into_iter().map(|(name, data)| (name.to_owned(), data.as_bytes().to_vec())).gather();
        write(&parts).unwrap_or_default()
    }

    fn part(bytes: &[u8], name: &str) -> Result<String, String> {
        let found = parts(bytes)?.into_iter().find(|(part, _)| part == name).ok_or("no such part")?;
        String::from_utf8(found.1).map_err(|e| e.to_string())
    }

    fn ours() -> Vec<String> {
        vec!["/home/ourlogin".to_owned()]
    }

    #[test]
    fn our_metadata_goes_and_the_guests_stays() -> Result<(), String> {
        let custom = |value: &str| format!("<Properties><property name=\"x\"><vt:lpwstr>{value}</vt:lpwstr></property></Properties>");
        let mut theirs = Theirs::new("Helper");
        theirs.learn(&docx("Ana", TEXT, &[("docProps/custom.xml", &custom("hers"))]));
        let ours_out = cleaned(&docx("ourlogin", TEXT, &[("docProps/custom.xml", &custom("ourlogin"))]), &ours(), &theirs)?;
        assert_eq!(part(&ours_out, "docProps/core.xml")?, "<?xml version=\"1.0\"?><cp:coreProperties><dc:title>A book</dc:title><cp:lastModifiedBy/></cp:coreProperties>");
        assert_eq!(part(&ours_out, "docProps/app.xml")?, "<Properties><Pages>3</Pages></Properties>");
        assert_eq!(part(&ours_out, "docProps/custom.xml")?, "<Properties></Properties>");
        assert_eq!(part(&ours_out, "word/document.xml")?, TEXT);
        // the guest once sent back a file made by us: our name stays ours
        theirs.learn(&docx("Helper", TEXT, &[]));
        let sent_back = cleaned(&docx("Helper", TEXT, &[]), &ours(), &theirs)?;
        assert!(!part(&sent_back, "docProps/core.xml")?.contains("Helper"));
        let theirs_out = cleaned(&docx("Ana", TEXT, &[("docProps/custom.xml", &custom("hers"))]), &ours(), &theirs)?;
        assert!(part(&theirs_out, "docProps/core.xml")?.contains("<dc:creator>Ana</dc:creator>"));
        assert!(part(&theirs_out, "docProps/app.xml")?.contains("Ana's Word"));
        assert!(part(&theirs_out, "docProps/custom.xml")?.contains("hers"));
        assert!(!part(&theirs_out, "docProps/core.xml")?.contains(OUR_TOOL), "our tool is ours also in a file they sent back");
        Ok(())
    }

    #[test]
    fn comments_changes_and_embedded_files_pass_only_when_they_are_the_guests() -> Result<(), String> {
        let change = |author: &str| format!("<w:document><w:ins w:id=\"1\" w:author=\"{author}\"><w:t>new</w:t></w:ins></w:document>");
        let comment = |author: &str| format!("<w:comments><w:comment w:author=\"{author}\"/></w:comments>");
        let mut theirs = Theirs::new("Helper");
        theirs.learn(&docx("Ana", &change("Ana"), &[("word/embeddings/a.xlsx", "her table")]));
        let hers = docx("Ana", &change("Ana"), &[("word/comments.xml", &comment("Ana")), ("word/embeddings/b.xlsx", "her table")]);
        let out = cleaned(&hers, &ours(), &theirs)?;
        assert_eq!(part(&out, "word/document.xml")?, change("Ana"));
        assert_eq!(part(&out, "word/comments.xml")?, comment("Ana"));
        let refused = |file: Vec<u8>, why: &str| match cleaned(&file, &ours(), &theirs) {
            Err(error) if error.contains(why) => Ok(()),
            other => Err(format!("expected {why:?}, got {:?}", other.map(|bytes| bytes.len()))),
        };
        refused(docx("x", &change("helper"), &[]), "tracked change by \"helper\"")?;
        refused(docx("x", TEXT, &[("word/comments.xml", &comment("helper"))]), "tracked change by \"helper\"")?;
        refused(docx("x", TEXT, &[("word/embeddings/a.xlsx", "our table")]), "embedded file")?;
        refused(docx("x", "<w:document><pic descr=\"/home/OurLogin/a.png\"/></w:document>", &[]), "/home/ourlogin")?;
        refused(docx("x", TEXT, &[("word/media/a.jpg", "Exif /home/ourlogin/a.png")]), "/home/ourlogin")?;
        cleaned(&docx("x", "<w:document><w:t>write to /home/ourlogin</w:t></w:document>", &[]), &ours(), &theirs)?;
        refused(b"PK".to_vec(), "not a readable .docx")
    }
}
