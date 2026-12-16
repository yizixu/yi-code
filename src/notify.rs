use crate::command::{command, executable};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    Completed,
    Mention,
    Approval,
    Question,
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBeep(utype: u32) -> i32;
}

pub fn play_sound(kind: AlertKind) {
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    #[cfg(windows)]
    {
        const MB_OK: u32 = 0x0000_0000;
        const MB_ICONEXCLAMATION: u32 = 0x0000_0030;
        let tone = match kind {
            AlertKind::Completed | AlertKind::Mention => MB_OK,
            AlertKind::Approval | AlertKind::Question => MB_ICONEXCLAMATION,
        };
        // SAFETY: Win32 MessageBeep is thread-safe and takes a plain flag value.
        unsafe {
            let _ = MessageBeep(tone);
        }
    }
    #[cfg(not(windows))]
    let _ = kind;
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {}
            other => out.push(other),
        }
    }
    out
}

fn toast_xml(title: &str, body: &str) -> String {
    format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual><audio silent="true"/></toast>"#,
        escape_xml(title),
        escape_xml(body),
    )
}

pub fn send_windows_toast(title: &str, body: &str) {
    if cfg!(any(test, feature = "acp-smoke")) {
        return;
    }
    let xml = toast_xml(title, body);
    let _ = std::thread::Builder::new()
        .name("yi-code-toast".into())
        .spawn(move || {
            let Ok(ps) = executable("powershell.exe") else {
                return;
            };
            let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
[void][Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime]
$doc = New-Object Windows.Data.Xml.Dom.XmlDocument
$doc.LoadXml($env:YI_TOAST_XML)
$toast = [Windows.UI.Notifications.ToastNotification]::new($doc)
$appId = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show($toast)
"#;
            let _ = command(&ps)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    script,
                ])
                .env("YI_TOAST_XML", xml)
                .status();
        });
}

#[cfg(test)]
mod tests {
    use super::{escape_xml, toast_xml};

    #[test]
    fn escapes_xml_in_toast_payload() {
        assert_eq!(
            escape_xml(r#"A & <B> "C" 'D'"#),
            "A &amp; &lt;B&gt; &quot;C&quot; &apos;D&apos;"
        );
        assert_eq!(
            escape_xml("测试\u{b}审批\0\u{1f}\u{fffe}\u{ffff}\t\n\r🔔"),
            "测试审批\t\n\r🔔"
        );
        let xml = toast_xml("yi-code · 需要审批", "会话 <demo> 等待确认");
        assert!(xml.contains("yi-code · 需要审批"));
        assert!(xml.contains("会话 &lt;demo&gt; 等待确认"));
        assert!(xml.contains(r#"<audio silent="true"/>"#));
    }
}
