//! Deterministic commands shared by dictation, keyboard and live voice.
use powerdive_windows::{desktop, navigation, visible};
use std::sync::atomic::AtomicBool;

#[derive(Debug, PartialEq)]
pub enum Control<'a> {
    Settings(powerdive_windows::settings_page::Page),
    Window(&'static str, &'a str),
    Type(&'a str),
    Navigate(&'static str, u32),
    Click(&'static str, Option<usize>, &'a str),
    Describe { scene: bool },
}

impl Control<'_> {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Settings(_) => "settings",
            Self::Window(..) => "window control",
            Self::Type(_) => "type",
            Self::Navigate(..) => "navigate",
            Self::Click(..) => "click",
            Self::Describe { .. } => "describe",
        }
    }
}

fn number(word: &str) -> Option<usize> {
    let word = word.trim_start_matches('#');
    match word {
        "one" | "first" => Some(1),
        "two" | "second" => Some(2),
        "three" | "third" => Some(3),
        "four" | "fourth" => Some(4),
        "five" | "fifth" => Some(5),
        "six" | "sixth" => Some(6),
        "seven" | "seventh" => Some(7),
        "eight" | "eighth" => Some(8),
        "nine" | "ninth" => Some(9),
        "ten" | "tenth" => Some(10),
        _ => ["st", "nd", "rd", "th"]
            .into_iter()
            .find_map(|suffix| word.strip_suffix(suffix))
            .unwrap_or(word)
            .parse()
            .ok(),
    }
}

fn navigation(text: &str) -> Option<Control<'_>> {
    let tab = ["switch to ", "go to ", "select "]
        .into_iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .unwrap_or(text);
    let tab = tab.strip_prefix("the ").unwrap_or(tab);
    if let Some(label) = tab.strip_prefix("tab ").or_else(|| tab.strip_suffix(" tab")) {
        let label = label.strip_prefix("number ").unwrap_or(label);
        let n = match label {
            "next" => return Some(Control::Navigate("next-tab", 0)),
            "previous" => return Some(Control::Navigate("previous-tab", 0)),
            "last" => Some(9),
            _ => number(label),
        };
        if let Some(n @ 1..=9) = n {
            return Some(Control::Navigate("tab", n as u32));
        }
    }
    let direct = match text {
        "new tab" | "open new tab" | "open a new tab" => "new-tab",
        "reopen tab"
        | "reopen closed tab"
        | "reopen last tab"
        | "reopen the last closed tab"
        | "reopen last closed tab" => "reopen-tab",
        "select all" => "select-all",
        "undo" => "undo",
        "redo" => "redo",
        "copy" => "copy",
        "paste" => "paste",
        "save" => "save",
        "find" | "find on page" | "find on the page" => "find",
        "go back" | "back" | "go back a page" | "previous page" => "back",
        "go forward" | "forward" | "go forward a page" => "forward",
        "refresh page" | "refresh the page" | "reload page" | "reload the page" | "refresh" | "reload" => "refresh",
        "page up" | "scroll up a page" | "scroll one page up" | "scroll up one page" => "pageup",
        "scroll down the page" | "scroll the page" => "down",
        "scroll up the page" => "up",
        "page down" | "scroll down a page" | "scroll one page down" | "scroll down one page" => "pagedown",
        "go to top" | "go to the top" => "top",
        "go to bottom" | "go to the bottom" => "bottom",
        _ => "",
    };
    if !direct.is_empty() {
        return Some(Control::Navigate(direct, 0));
    }
    let tail = text.strip_prefix("scroll")?;
    if !tail.is_empty() && !tail.starts_with(' ') {
        return None;
    }
    let tail = tail
        .trim()
        .trim_start_matches("the page ")
        .trim_end_matches(" of the page");
    let tail = tail
        .trim_start_matches("all the way ")
        .trim_start_matches("to ")
        .trim_start_matches("the ");
    if matches!(tail, "top" | "up to the top" | "up all the way") {
        return Some(Control::Navigate("top", 0));
    }
    if matches!(tail, "bottom" | "down to the bottom" | "down all the way") {
        return Some(Control::Navigate("bottom", 0));
    }
    if matches!(tail, "a little" | "a bit" | "a little bit" | "slightly") {
        return Some(Control::Navigate("down", 1));
    }
    if matches!(tail, "more" | "a lot") {
        return Some(Control::Navigate("down", 8));
    }
    let mut parts = tail.split_whitespace();
    let dir = match parts.next().unwrap_or("down") {
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        _ => return None,
    };
    let amount = match parts.collect::<Vec<_>>().as_slice() {
        [] => 3,
        ["a", "little"] | ["a", "little", "bit"] | ["a", "bit", "more"] | ["a", "bit"] | ["slightly"] => 1,
        ["a", "lot"] | ["more"] => 8,
        [n] | [n, "notches" | "steps" | "times" | "lines"] => u32::try_from(number(n)?).ok()?.clamp(1, 30),
        _ => return None,
    };
    Some(Control::Navigate(dir, amount))
}

pub fn parse_original<'a>(raw: &'a str, normalized: &'a str) -> Option<Control<'a>> {
    if normalized == "type" || normalized.starts_with("type ") {
        // Only the command prefix is normalized. Keep punctuation and spacing in the payload.
        let mut rest = raw.trim_start();
        while let Some((word, tail)) = rest.split_once(char::is_whitespace) {
            if word.eq_ignore_ascii_case("type") {
                return (!tail.trim().is_empty()).then_some(Control::Type(tail));
            }
            rest = tail.trim_start();
        }
        return None;
    }
    if let Some(app) = normalized
        .strip_prefix("switch to ")
        .or_else(|| normalized.strip_prefix("focus "))
        && !app
            .split_whitespace()
            .any(|w| matches!(w, "tab" | "and" | "then" | "or"))
        && !app.is_empty()
    {
        return Some(Control::Window(
            "focus",
            app.trim_start_matches("the ").trim_end_matches(" window"),
        ));
    }
    parse(normalized)
}

pub fn parse(text: &str) -> Option<Control<'_>> {
    let text = text.trim_end_matches(" for me").trim_end_matches(" please");
    if let Some(page) = powerdive_windows::settings_page::Page::parse(text) {
        return Some(Control::Settings(page));
    }
    if let Some(c) = navigation(text) {
        return Some(c);
    }
    if matches!(
        text,
        "list links"
            | "list the links"
            | "show links"
            | "list visible links"
            | "list the visible links"
            | "what links are on screen"
            | "read the links"
            | "what's on screen"
            | "what is on screen"
            | "what is on my screen"
            | "what's on my screen"
            | "what's on the screen"
            | "what is on the screen"
            | "describe my screen"
            | "describe the screen"
    ) {
        return Some(Control::Describe {
            scene: !text.contains("links"),
        });
    }
    if text.split_whitespace().any(|w| {
        matches!(
            w,
            "and" | "or" | "then" | "except" | "without" | "after" | "before" | "instead" | "unless" | "don't" | "not"
        )
    }) {
        return None;
    }
    match text {
        "click minimize" | "click the minimize button" | "click on the minimize button" | "minimize the window" => {
            return Some(Control::Window("minimize", ""));
        }
        "click maximize" | "click the maximize button" | "click on the maximize button" => {
            return Some(Control::Window("maximize", ""));
        }
        _ => {}
    }
    let (verb, rest) = if let Some(label) = text.strip_prefix("go to ") {
        ("follow", label)
    } else {
        text.split_once(' ').unwrap_or((text, ""))
    };
    let action = match verb {
        "minimize" | "minimise" => "minimize",
        "maximize" | "maximise" => "maximize",
        "restore" | "unminimize" | "unminimise" => "restore",
        "close" | "quit" | "exit" => "close",
        _ => "",
    };
    if !action.is_empty() {
        if action == "restore" && matches!(rest, "" | "it" | "that" | "that window" | "the minimized window") {
            return Some(Control::Window("restore-last", ""));
        }
        let name = rest.trim_start_matches("the ").trim_start_matches("my ");
        if name.is_empty() && action == "close" {
            return None;
        }
        if matches!(
            name,
            "" | "it"
                | "this"
                | "that"
                | "this one"
                | "window"
                | "app"
                | "this app"
                | "that app"
                | "current app"
                | "active app"
                | "this window"
                | "current window"
                | "active window"
                | "that window"
                | "foreground window"
        ) {
            return Some(Control::Window(action, ""));
        }
        if name.contains([',', ';', ':', '/', '\\'])
            || name.split_whitespace().any(|w| {
                matches!(
                    w,
                    "tab"
                        | "tabs"
                        | "link"
                        | "file"
                        | "folder"
                        | "page"
                        | "menu"
                        | "all"
                        | "everything"
                        | "to"
                        | "on"
                        | "in"
                        | "with"
                        | "for"
                        | "from"
                )
            })
        {
            return None;
        }
        return Some(Control::Window(
            action,
            name.trim_end_matches(" window").trim_end_matches(" app"),
        ));
    }
    if !matches!(verb, "click" | "open" | "select" | "follow" | "press" | "tap") {
        return None;
    }
    let target = rest
        .trim_start_matches("on ")
        .trim_start_matches("the ")
        .trim_start_matches("visible ")
        .trim_end_matches(" on the page")
        .trim_end_matches(" on this page")
        .trim_end_matches(" on my screen")
        .trim_end_matches(" on the screen");
    if matches!(
        target,
        "" | "it" | "this" | "that" | "that one" | "this one" | "that link" | "this link"
    ) {
        return None;
    }
    for (noun, kind) in [
        ("search result", "result"),
        ("result", "result"),
        ("hyperlink", "link"),
        ("link", "link"),
        ("button", "button"),
        ("one", "link"),
    ] {
        let (label, explicit) = if let Some(a) = target.strip_suffix(noun).and_then(|t| t.strip_suffix(' ')) {
            (a, true)
        } else if let Some(a) = target.strip_prefix(noun).and_then(|t| t.strip_prefix(' ')) {
            (
                a.trim_start_matches("number ")
                    .trim_start_matches("called ")
                    .trim_start_matches("for "),
                true,
            )
        } else {
            ("", false)
        };
        if explicit {
            let label = label.trim_end_matches(" visible").trim_end_matches(" blue");
            if let Some(index) = number(label) {
                return Some(Control::Click(kind, Some(index), ""));
            }
            if noun != "one" && !label.is_empty() {
                return Some(Control::Click(kind, None, label));
            }
        }
    }
    if verb == "click" && !matches!(target, "here" | "there" | "link" | "button" | "result") {
        if let Some(n) = number(target) {
            return Some(Control::Click("link", Some(n), ""));
        }
        return Some(Control::Click("link", None, target));
    }
    None
}

impl Control<'_> {
    pub fn run(&self, pointer: Option<&desktop::Pointer>, stop: &AtomicBool) -> Result<String, String> {
        match *self {
            Self::Settings(page) => page.open(stop),
            Self::Window(action, name) => {
                desktop::window_action(action, name, pointer, stop)?;
                Ok(match action {
                    "focus" => "Switched windows",
                    "minimize" => "Minimized",
                    "maximize" => "Maximized",
                    "restore" | "restore-last" => "Restored",
                    _ => "Close requested",
                }
                .into())
            }
            Self::Type(text) => {
                navigation::type_text(text, stop)?;
                Ok("Typed text".into())
            }
            Self::Navigate(action, n) => {
                navigation::navigate(action, n, stop)?;
                Ok(match action {
                    "up" | "down" | "left" | "right" => format!("Scrolling {action}"),
                    "back" => "Going back".into(),
                    "forward" => "Going forward".into(),
                    "refresh" => "Refreshing".into(),
                    "pageup" => "Page up".into(),
                    "pagedown" => "Page down".into(),
                    "top" | "bottom" => format!("Going to the {action}"),
                    "tab" if n == 9 => "Last tab".into(),
                    "tab" => format!("Tab {n}"),
                    _ => action.replace('-', " "),
                })
            }
            Self::Click(kind, n, name) => {
                visible::click(kind, n, name, pointer, stop)?;
                Ok(match n {
                    Some(i) => format!("Activated {kind} {i}"),
                    None => format!("Activated {kind} · {name}"),
                })
            }
            Self::Describe { scene } => visible::describe(scene, stop),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Control::*, parse};
    #[test]
    fn literal_typing() {
        use super::parse_original;
        assert_eq!(
            parse_original("Please TYPE Hi,  世界 and Me!", "type hi, 世界 and me"),
            Some(Type("Hi,  世界 and Me!"))
        );
        assert_eq!(parse_original("Type please", "type"), Some(Type("please")));
        assert_eq!(parse_original("type ", "type"), None);
        assert_eq!(parse_original("Copy.", "copy"), Some(Navigate("copy", 0)));
    }

    #[test]
    fn tabs_and_editing() {
        for (phrase, action, n) in [
            ("next tab", "next-tab", 0),
            ("switch to the previous tab", "previous-tab", 0),
            ("open a new tab", "new-tab", 0),
            ("reopen last closed tab", "reopen-tab", 0),
            ("go to the third tab", "tab", 3),
            ("switch to tab number eight", "tab", 8),
            ("last tab", "tab", 9),
            ("select all", "select-all", 0),
            ("find on page", "find", 0),
        ] {
            assert_eq!(parse(phrase), Some(Navigate(action, n)));
        }
        for action in ["copy", "paste", "save", "find", "undo", "redo"] {
            assert_eq!(parse(action), Some(Navigate(action, 0)));
        }
        for phrase in ["tab 0", "tab 10", "go to tab ten", "paste and save", "copy everything"] {
            assert_eq!(parse(phrase), None);
        }
    }

    #[test]
    fn window_intents_are_disjoint() {
        for s in [
            "minimize",
            "minimise it",
            "minimize the current window",
            "minimize this app",
        ] {
            assert_eq!(parse(s), Some(Window("minimize", "")));
        }
        assert_eq!(
            parse("minimize the t3 code window"),
            Some(Window("minimize", "t3 code"))
        );
        assert_eq!(parse("maximize chrome"), Some(Window("maximize", "chrome")));
        assert_eq!(parse("restore it"), Some(Window("restore-last", "")));
        assert_eq!(parse("click on the minimize button"), Some(Window("minimize", "")));
        assert_eq!(parse("restore paint"), Some(Window("restore", "paint")));
        assert_eq!(parse("close this window"), Some(Window("close", "")));
        for s in [
            "close",
            "close this tab",
            "close or minimize chrome",
            "do not close",
            "minimize and close paint",
            "close all windows",
        ] {
            assert_eq!(parse(s), None);
        }
    }
    #[test]
    fn screen_targets() {
        for s in [
            "click on the second link",
            "open the 2nd link",
            "click link number two",
            "click the second one",
            "click on the second visible link",
            "click the second link on the page",
        ] {
            assert_eq!(parse(s), Some(Click("link", Some(2), "")), "{s}");
        }
        assert_eq!(
            parse("click the second search result"),
            Some(Click("result", Some(2), ""))
        );
        assert_eq!(
            parse("open the tetris game link"),
            Some(Click("link", None, "tetris game"))
        );
        assert_eq!(parse("click the play button"), Some(Click("button", None, "play")));
        assert_eq!(parse("list links"), Some(Describe { scene: false }));
        assert_eq!(parse("go to the second result"), Some(Click("result", Some(2), "")));
        assert_eq!(parse("open t3 code"), None);
        assert_eq!(parse("click it"), None);
        assert_eq!(parse("what's on my screen"), Some(Describe { scene: true }));
    }
    #[test]
    fn scroll_and_history() {
        for (line, dir, n) in [
            ("scroll", "down", 3),
            ("scroll up a bit", "up", 1),
            ("scroll down a little bit", "down", 1),
            ("scroll down five times", "down", 5),
            ("scroll to the bottom", "bottom", 0),
            ("scroll down a page", "pagedown", 0),
            ("go back", "back", 0),
            ("scroll up 999", "up", 30),
        ] {
            assert_eq!(parse(line), Some(Navigate(dir, n)));
        }
        assert_eq!(parse("scroll until you see tetris"), None);
    }
}
