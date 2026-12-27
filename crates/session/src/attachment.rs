use crate::i18n::t;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ImageAttachment {
    pub name: String,
    pub mime_type: String,
    pub data: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct FileAttachment {
    pub name: String,
    pub uri: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ContextAttachment {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub content: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Attachments {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<ContextAttachment>,
}

impl Attachments {
    pub fn is_empty(&self) -> bool {
        self.images.is_empty() && self.files.is_empty() && self.contexts.is_empty()
    }

    pub fn prompt_text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.files.is_empty() && self.contexts.is_empty() {
            return Cow::Borrowed(text);
        }
        let mut result = text.to_owned();
        for ctx in &self.contexts {
            let content = ctx.content.trim();
            if content.is_empty() {
                continue;
            }
            if !result.trim().is_empty() {
                result.push_str("\n\n");
            }
            result.push_str(content);
        }
        if !self.files.is_empty() {
            if !result.trim().is_empty() {
                result.push_str("\n\n");
            }
            result.push_str(t("Attachments:", "附件："));
            for file in &self.files {
                result.push_str("\n- [");
                for ch in file.name.chars() {
                    if matches!(ch, '[' | ']' | '`' | '*' | '_' | '~' | '&' | '\\') {
                        result.push('\\');
                    }
                    result.push(ch);
                }
                result.push_str("](<");
                result.push_str(&file.uri);
                result.push_str(">)");
            }
        }
        Cow::Owned(result)
    }
}
