//! A PDF made fit to leave our systems: without its metadata, and refused when it names our machines or accounts anywhere.
use crate::shared::GatherExt as _;
use lopdf::{Dictionary, Document, Object, Stream};

/// Largest decoded stream looked into: an A3 page in 4 colours at 600 dpi has about 280 MB.
const STREAM_BYTES_MAX: usize = 512 << 20;
/// Filters of pictures, whose data is searched as it stands (a JPEG holds its notes, e.g. author and software, unpacked).
const PICTURE_FILTERS: [&[u8]; 4] = [b"DCTDecode", b"DCT", b"JPXDecode", b"CCITTFaxDecode"];

/// The PDF `bytes` without its document information (title, author, software, dates), XMP metadata, private data of programs and leftovers of
/// earlier versions; pages, pictures and fonts stay as they are.
/// An error when it is encrypted, holds embedded files, cannot be searched through, or when one of `ours` (compared without case, at least 1 character)
/// still stands in a text, name or decoded stream.
/// What the pages show is searched only as far as its text is stored as letters: with most embedded fonts it is not, so a reader must check the pages.
/// Takes well under 1 s of one core for usual files of 10 MB, more when they hold large unpacked pictures; memory as large as the largest such picture.
pub fn cleaned(bytes: &[u8], ours: &[String]) -> Result<Vec<u8>, String> {
    let mut doc = Document::load_mem(bytes).map_err(|e| format!("is not a readable PDF: {e}"))?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("is encrypted; save it without a password".to_owned());
    }
    let n_pages = doc.get_pages().len();
    if n_pages == 0 {
        return Err("is not a readable PDF: no pages found".to_owned());
    }
    doc.trailer.remove(b"Info");
    for object in doc.objects.values_mut() {
        strip(object);
    }
    doc.prune_objects();
    let ours: Vec<Vec<u8>> = ours.iter().map(|word| word.to_lowercase().into_bytes()).gather();
    search_dict(&doc.trailer, &ours)?;
    for object in doc.objects.values() {
        search(object, &ours)?;
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| format!("could not be written without its metadata: {e}"))?;
    let n_pages_out = Document::load_mem(&out).map_or(0, |doc| doc.get_pages().len());
    if n_pages_out != n_pages {
        return Err(format!("could not be written without its metadata: {n_pages_out} of {n_pages} pages left"));
    }
    Ok(out)
}

fn strip(object: &mut Object) {
    let dict = match object {
        Object::Array(items) => return items.iter_mut().for_each(strip),
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &mut stream.dict,
        _ => return,
    };
    for key in ["Metadata", "PieceInfo", "LastModified"] {
        dict.remove(key.as_bytes());
    }
    // MuPDF names itself here too. Elsewhere, "Info" can be the name of a picture or font.
    if dict.has_type(b"Catalog") {
        dict.remove(b"Info");
    }
    dict.iter_mut().for_each(|(_, value)| strip(value));
}

fn search(object: &Object, ours: &[Vec<u8>]) -> Result<(), String> {
    match object {
        Object::Array(items) => items.iter().try_for_each(|item| search(item, ours)),
        Object::Dictionary(dict) => search_dict(dict, ours),
        Object::String(text, _) | Object::Name(text) => search_bytes(text, ours),
        Object::Stream(stream) => {
            search_dict(&stream.dict, ours)?;
            search_bytes(&decoded(stream)?, ours)
        }
        _ => Ok(()),
    }
}

fn search_dict(dict: &Dictionary, ours: &[Vec<u8>]) -> Result<(), String> {
    if dict.has(b"EF") {
        return Err("holds an embedded file; take it out".to_owned());
    }
    dict.iter().try_for_each(|(key, value)| search_bytes(key, ours).and_then(|()| search(value, ours)))
}

pub(crate) fn search_bytes(bytes: &[u8], ours: &[Vec<u8>]) -> Result<(), String> {
    let lower = bytes.to_ascii_lowercase();
    // PDF texts are 1 byte a letter or UTF-16, where our words have a zero byte between their letters.
    let wide = |word: &[u8]| word.iter().flat_map(|&byte| [0, byte]).skip(1).gather::<Vec<u8>>();
    match ours.iter().find(|word| contains(&lower, word) || contains(&lower, &wide(word))) {
        Some(word) => Err(format!("holds {:?}, which names our machines or accounts; make it again without that", String::from_utf8_lossy(word))),
        None => Ok(()),
    }
}

fn contains(bytes: &[u8], word: &[u8]) -> bool {
    bytes.windows(word.len()).any(|window| window == word)
}

/// The data of `stream` with every packing but that of pictures undone.
fn decoded(stream: &Stream) -> Result<Vec<u8>, String> {
    let filters = stream.filters().unwrap_or_default();
    let n_unpacked = filters.iter().take_while(|filter| !PICTURE_FILTERS.contains(filter) && **filter != b"JBIG2Decode").count();
    let unpacked: Vec<Object> = filters[..n_unpacked].iter().map(|filter| Object::Name(filter.to_vec())).gather();
    let mut stream = stream.clone();
    stream.dict.set("Filter", unpacked);
    stream.get_plain_content_with_limit(STREAM_BYTES_MAX).map_err(|e| format!("cannot be searched for private words: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn ours() -> Vec<String> {
        ["/home/", "ourlogin"].map(str::to_owned).to_vec()
    }

    /// One page with a picture, all metadata naming us; `edit` changes it before it is written.
    fn pdf(edit: impl Fn(&mut Document, lopdf::ObjectId)) -> Result<Vec<u8>, String> {
        let mut doc = Document::with_version("1.4");
        let xmp = doc.add_object(Stream::new(dictionary! {"Type" => "Metadata"}, b"<x>/home/ourlogin/book</x>".to_vec()));
        let picture = doc.add_object(Stream::new(
            dictionary! {"Subtype" => "Image", "Filter" => "DCTDecode", "Metadata" => xmp},
            b"\xff\xd8 picture".to_vec(),
        ));
        let mut text = Stream::new(dictionary! {}, b"BT (once upon a time) Tj ET ".repeat(20));
        text.compress().map_err(|e| e.to_string())?;
        let text = doc.add_object(text);
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => text, "Resources" => dictionary! {"XObject" => dictionary! {"P" => picture}},
            "PieceInfo" => dictionary! {"Tool" => Object::string_literal("ourlogin")},
        });
        doc.objects.insert(pages, dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1}.into());
        let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages, "Metadata" => xmp, "Info" => dictionary! {"Producer" => Object::string_literal("InnerTool 1.0")}});
        let info = doc.add_object(dictionary! {"Author" => Object::string_literal("OurLogin"), "Producer" => Object::string_literal("SomeTool 1.0")});
        doc.add_object(Object::string_literal("left over /home/x"));
        doc.trailer.set("Root", catalog);
        doc.trailer.set("Info", info);
        edit(&mut doc, page);
        let mut out = Vec::new();
        doc.save_to(&mut out).map_err(|e| e.to_string())?;
        Ok(out)
    }

    #[test]
    fn metadata_goes_and_pages_stay() -> Result<(), String> {
        let before = pdf(|_, _| ())?;
        let after = cleaned(&before, &ours())?;
        for word in ["OurLogin", "ourlogin", "/home/", "SomeTool", "InnerTool", "PieceInfo"] {
            assert!(contains(&before, word.as_bytes()), "{word} was not there before");
            assert!(!contains(&after, word.as_bytes()), "{word} is left");
        }
        let (before, after) = (Document::load_mem(&before), Document::load_mem(&after));
        let (before, after) = (before.map_err(|e| e.to_string())?, after.map_err(|e| e.to_string())?);
        let page = |doc: &Document| doc.get_page_content(doc.get_pages()[&1]);
        assert_eq!(page(&before), page(&after));
        assert!(after.objects.values().any(|o| o.as_stream().is_ok_and(|s| s.content == b"\xff\xd8 picture")));
        Ok(())
    }

    #[test]
    fn what_still_names_us_or_cannot_be_searched_is_refused() -> Result<(), String> {
        let refused = |edit: &dyn Fn(&mut Document, lopdf::ObjectId), why: &str| -> Result<(), String> {
            match cleaned(&pdf(edit)?, &ours()) {
                Err(error) if error.contains(why) => Ok(()),
                other => Err(format!("expected {why:?}, got {:?}", other.map(|bytes| bytes.len()))),
            }
        };
        let set = |doc: &mut Document, page, key: &str, value: Object| {
            if let Ok(dict) = doc.get_object_mut(page).and_then(Object::as_dict_mut) {
                dict.set(key, value);
            }
        };
        let add = |doc: &mut Document, page, dict: Dictionary, content: &[u8]| {
            let id = doc.add_object(Stream::new(dict, content.to_vec()));
            set(doc, page, "Thumb", id.into());
        };
        refused(&|doc, page| set(doc, page, "Note", Object::string_literal("file:///HOME/x")), "/home/")?;
        let wide: Vec<u8> = [0xfe, 0xff].into_iter().chain("OurLogin".bytes().flat_map(|b| [0, b])).gather();
        refused(&|doc, page| set(doc, page, "Note", Object::string_literal(wide.clone())), "ourlogin")?;
        refused(&|doc, page| add(doc, page, dictionary! {"Filter" => "DCTDecode"}, b"\xff\xd8 by ourlogin"), "ourlogin")?;
        // "ourlogin" in hexadecimal digits, around a JPEG
        let chain = || dictionary! {"Filter" => vec!["ASCIIHexDecode".into(), "DCTDecode".into()]};
        refused(&|doc, page| add(doc, page, chain(), b"6f75726c6f67696e>"), "ourlogin")?;
        refused(&|doc, page| add(doc, page, dictionary! {"Filter" => "Unknown"}, b"x"), "cannot be searched")?;
        refused(&|doc, page| set(doc, page, "FS", dictionary! {"EF" => dictionary! {}}.into()), "embedded file")?;
        let packed = |doc: &mut Document, page| {
            let mut stream = Stream::new(dictionary! {}, b"/home/x ".repeat(50));
            let _ = stream.compress();
            let id = doc.add_object(stream);
            set(doc, page, "Thumb", id.into());
        };
        refused(&packed, "/home/")?;
        assert!(cleaned(b"PK not a pdf", &ours()).is_err());
        Ok(())
    }
}
