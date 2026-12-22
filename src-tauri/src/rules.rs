//! The text and colour rules from LeadSniper.ahk, without regex.

/// ALLOWED_URL := "i)^https?://(bo\.travelbusinessclass\.com/(leads|experts)/|([^/]+\.)?tmgbo\.com([/:?#]|$))"
/// An address that can't be read is allowed ("don't block").
pub fn allowed_url(url: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    let u = url.to_ascii_lowercase();
    let rest = if let Some(r) = u.strip_prefix("https://") {
        r
    } else if let Some(r) = u.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    if rest.starts_with("bo.travelbusinessclass.com/leads/") || rest.starts_with("bo.travelbusinessclass.com/experts/") {
        return true;
    }
    // ([^/]+\.)?tmgbo\.com([/:?#]|$)  — the host, up to the first / : ? or #
    let end = rest.find(['/', ':', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    if host == "tmgbo.com" {
        return true;
    }
    // "([^/]+\.)?" can't contain "/", and the regex needs ".tmgbo.com" right before the end
    host.ends_with(".tmgbo.com") && host.len() > ".tmgbo.com".len()
}

/// IsYellow: R > 180 && G > 120 && B < 110 && R - B > 100 (colour as 0xRRGGBB)
pub fn is_yellow(c: u32) -> bool {
    let (r, g, b) = (((c >> 16) & 0xFF) as i32, ((c >> 8) & 0xFF) as i32, (c & 0xFF) as i32);
    r > 180 && g > 120 && b < 110 && r - b > 100
}

const LEAD_A: &str = "new lead #";
const LEAD_B: &str = " was assigned to you";
pub const STOPS: [&str; 2] = ["Please add at least one PQ to your lead taken previously", "Your lead limit for today has been reached"];

/// Words to look for when pop-ups have no class name (the RegEx fallback in ToastTexts).
pub const TOAST_PARTS: &[&str] = &["was assigned to you", STOPS[0], STOPS[1]];

/// LEAD_RE := "New lead #(\d+) was assigned to you" (any case) -> the lead number
pub fn lead_number(text: &str) -> Option<String> {
    let low = text.to_lowercase();
    let mut from = 0;
    while let Some(i) = low[from..].find(LEAD_A) {
        let start = from + i + LEAD_A.len();
        let digits: String = low[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && low[start + digits.len()..].starts_with(LEAD_B) {
            return Some(digits);
        }
        from = start;
    }
    None
}

/// STOP_RE (any case)
pub fn is_stop(text: &str) -> bool {
    let low = text.to_lowercase();
    STOPS.iter().any(|s| low.contains(&s.to_lowercase()))
}

pub fn stop_visible(texts: &[String]) -> bool {
    texts.iter().any(|t| is_stop(t))
}

/// "Request" or "Req" as a word, any capitals (also "requests", "reqs"), not "required" or "requirement".
pub fn is_request(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w.to_lowercase().as_str(), "req" | "reqs" | "request" | "requests"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages() {
        assert!(allowed_url(""));
        assert!(allowed_url("https://bo.travelbusinessclass.com/leads/"));
        assert!(allowed_url("https://bo.travelbusinessclass.com/leads/new?x=1"));
        assert!(allowed_url("HTTPS://BO.travelbusinessclass.com/experts/12"));
        assert!(allowed_url("http://tmgbo.com"));
        assert!(allowed_url("https://tmgbo.com/leads"));
        assert!(allowed_url("https://app.tmgbo.com:8080/x"));
        assert!(allowed_url("https://a.b.tmgbo.com?q"));
        assert!(!allowed_url("https://bo.travelbusinessclass.com/leadsx"));
        assert!(!allowed_url("https://bo.travelbusinessclass.com/"));
        assert!(!allowed_url("https://tmgbo.com.evil.net/"));
        assert!(!allowed_url("https://nottmgbo.com/"));
        assert!(!allowed_url("bo.travelbusinessclass.com/leads/"));
        assert!(!allowed_url("https://google.com/?u=tmgbo.com"));
    }

    #[test]
    fn yellow_from_the_log() {
        // every colour in LeadSniper.log that fired
        for c in [0xF2BF38, 0xFBBF24, 0xF4C754, 0xF3BE36, 0xFBC435, 0xEEB626, 0xF9C335] {
            assert!(is_yellow(c), "{c:06X}");
        }
        for c in [0xFFFFFF, 0xE5E7EB, 0x9CA3AF, 0x1B2A4A, 0xDC2626, 0x22C55E, 0xFFFF00 & 0xB4FF00] {
            assert!(!is_yellow(c), "{c:06X}");
        }
        assert!(!is_yellow(0xB46E6E)); // R=180 is not > 180
    }

    #[test]
    fn toasts() {
        assert_eq!(lead_number("New lead #693901 was assigned to you").as_deref(), Some("693901"));
        assert_eq!(lead_number("Info: new lead #12 was assigned to you!").as_deref(), Some("12"));
        assert_eq!(lead_number("New lead # was assigned to you"), None);
        assert_eq!(lead_number("New lead #12 was given to you"), None);
        assert!(is_stop("Please add at least one PQ to your lead taken previously before requesting another one"));
        assert!(is_stop("your lead limit for today has been reached."));
        assert!(!is_stop("Lead already taken"));
        assert!(stop_visible(&["x".into(), "Your lead limit for today has been reached".into()]));
    }

    #[test]
    fn request_words() {
        for t in ["Request", "req", "New REQ for Paris", "request: JFK-LHR", "2 requests", "Req.", "need a req!"] {
            assert!(is_request(t), "{t}");
        }
        for t in ["required docs", "requirement", "prequel", "frequent flyer", "RingCentral", ""] {
            assert!(!is_request(t), "{t}");
        }
    }
}

// ------------------------------------------------------------------ RC: who may get a "+"

/// Supervisors (full names, from the team sheet)
pub const RC_SUPERVISORS: &[&str] = &[
    "Victor Grant", "Martin Belfort", "Owen Walker", "Sebastian Bernaz", "Ian Brown",
    "Daskin Edwards", "Elliot Rowan", "Eugene Capri", "Miguel Moretti", "Zane Malik",
];

/// Customer service (first names only, as on the CS schedule)
pub const RC_CS: &[&str] = &[
    // KIV CS
    "Carson", "Alicia", "Cinthy", "Steffony", "Alfred", "Ness", "Bucky", "Sarah", "Jacklyn", "Florence",
    "Adrian", "Maynard", "Walter", "Axel",
    // CAI CS
    "Kiesha", "Otto", "Alaric", "Lucian", "Chad", "Enzo", "Milo", "Idris", "Nathaniel", "Edwin",
    // schedule changes, verification, concierge, special services
    "Hannah", "Nada", "Amanda", "Mary", "Milly", "Aiden", "Roxy", "Vivienne", "Sonya", "Anthony",
];

fn words_of(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-').filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

/// Which employee sent this notification, if any. A line counts when it is (or starts with)
/// a supervisor's full name, or starts with a CS first name ("Chad Moore", "Chad: request").
pub fn rc_employee(lines: &[String]) -> Option<String> {
    for line in lines {
        for part in line.split([':', ',', '\n']) {
            let w = words_of(part);
            if w.is_empty() {
                continue;
            }
            for s in RC_SUPERVISORS {
                let sw = words_of(s);
                if w.len() >= sw.len() && w[..sw.len()] == sw[..] {
                    return Some(s.to_string());
                }
            }
            if let Some(c) = RC_CS.iter().find(|c| w[0] == c.to_lowercase()) {
                return Some(format!("{c} (CS)"));
            }
        }
    }
    None
}

/// A text message (SMS) rather than a RingCentral chat message: never answered.
pub fn rc_is_text(lines: &[String]) -> bool {
    lines.iter().any(|l| {
        let low = l.to_lowercase();
        let digits = l.chars().filter(|c| c.is_ascii_digit()).count();
        low.contains("text message") || low.contains("sms") || low.contains("new text") || low.contains("mms")
            || (digits >= 7 && l.chars().all(|c| c.is_ascii_digit() || " +-().".contains(c)))
    })
}

#[cfg(test)]
mod rc_tests {
    use super::*;
    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn employees() {
        assert_eq!(rc_employee(&v(&["Zane Malik", "request"])), Some("Zane Malik".into()));
        assert_eq!(rc_employee(&v(&["Sales CAI", "Chad Moore: request"])), Some("Chad (CS)".into()));
        assert_eq!(rc_employee(&v(&["John Smith", "request"])), None);
        assert_eq!(rc_employee(&v(&["Zane", "request"])), None); // supervisors need the full name
        assert_eq!(rc_employee(&v(&["Richard", "I have a request"])), None);
    }
    #[test]
    fn texts() {
        assert!(rc_is_text(&v(&["(555) 123-4567", "request"])));
        assert!(rc_is_text(&v(&["New text message", "req"])));
        assert!(!rc_is_text(&v(&["Zane Malik", "request"])));
    }
}
