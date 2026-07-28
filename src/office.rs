use std::path::Path;
use std::fs::File;
use std::io::Read;

pub fn extract_docx_text(path: &Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    
    // DOCX main content is in word/document.xml
    let mut doc_file = archive.by_name("word/document.xml")?;
    let mut xml_content = String::new();
    doc_file.read_to_string(&mut xml_content)?;
    
    // Extract text from w:t tags
    let text = extract_tags_content(&xml_content, "w:t");
    Ok(text)
}

pub fn extract_pptx_text(path: &Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut combined_text = String::new();
    
    // PPTX slides are named ppt/slides/slide1.xml, ppt/slides/slide2.xml, etc.
    for i in 1..200 {
        let slide_name = format!("ppt/slides/slide{}.xml", i);
        if let Ok(mut slide_file) = archive.by_name(&slide_name) {
            let mut xml_content = String::new();
            slide_file.read_to_string(&mut xml_content)?;
            let slide_text = extract_tags_content(&xml_content, "a:t");
            if !slide_text.trim().is_empty() {
                combined_text.push_str(&slide_text);
                combined_text.push_str("\n\n");
            }
        } else {
            // Stop when slide file is not found (assuming sequential slide numbering)
            if i > 1 {
                break;
            }
        }
    }
    
    Ok(combined_text)
}

pub fn extract_xlsx_text(path: &Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    
    let mut xml_content = String::new();
    if let Ok(mut strings_file) = archive.by_name("xl/sharedStrings.xml") {
        let _ = strings_file.read_to_string(&mut xml_content);
    }
    
    let text = extract_tags_content(&xml_content, "t");
    Ok(text)
}

// Simple XML tag content extractor that does not require XML parsing crates
fn extract_tags_content(xml: &str, tag_name: &str) -> String {
    let mut result = String::new();
    let mut current_pos = 0;
    
    let start_pattern = format!("<{}", tag_name);
    let end_tag = format!("</{}>", tag_name);
    
    while let Some(start_idx) = xml[current_pos..].find(&start_pattern) {
        let actual_start_idx = current_pos + start_idx;
        let next_char_pos = actual_start_idx + start_pattern.len();
        
        // Ensure we don't index out of bounds
        if next_char_pos < xml.len() {
            let next_char = xml.as_bytes()[next_char_pos] as char;
            if next_char == ' ' || next_char == '>' || next_char == '/' {
                if let Some(tag_close_idx) = xml[actual_start_idx..].find('>') {
                    let content_start = actual_start_idx + tag_close_idx + 1;
                    if let Some(end_idx) = xml[content_start..].find(&end_tag) {
                        let content_end = content_start + end_idx;
                        let text_segment = &xml[content_start..content_end];
                        
                        // Decode XML entities
                        let decoded = text_segment
                            .replace("&amp;", "&")
                            .replace("&lt;", "<")
                            .replace("&gt;", ">")
                            .replace("&quot;", "\"")
                            .replace("&apos;", "'");
                        
                        if !decoded.trim().is_empty() {
                            result.push_str(&decoded);
                            result.push(' ');
                        }
                        current_pos = content_end + end_tag.len();
                        continue;
                    }
                }
            }
        }
        current_pos = actual_start_idx + start_pattern.len();
    }
    
    result
}
