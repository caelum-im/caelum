// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Error messages as people read them.

use std::borrow::Cow;

/// How a browser's JavaScript errors appear in a Rust error's text.
const JS_VALUE: &str = "JsValue(";

/// What browsers say when a request fails before any answer: Chromium,
/// Firefox and Safari. The page is not told whether the server was out of
/// reach or refused to answer this page (CORS).
const FETCH_FAILED: [&str; 3] = [
    "TypeError: Failed to fetch",
    "TypeError: NetworkError when attempting to fetch resource.",
    "TypeError: Load failed",
];

/// `message` without the stack traces of the JavaScript errors in it. In
/// the browser an error from JavaScript comes as
/// `JsValue(TypeError: Failed to fetch\nTypeError: Failed to fetch\n    at …)`,
/// whose first line is all a person can use. Elsewhere messages hold no
/// such errors and pass unchanged.
pub(crate) fn readable(message: &str) -> Cow<'_, str> {
    let Some(start) = message.find(JS_VALUE) else {
        return Cow::Borrowed(message);
    };
    let inner = &message[start + JS_VALUE.len()..];
    // A one-line error closes its parenthesis on its line, and what follows
    // it still counts. A longer one ends with its stack trace, and with it
    // the message.
    let (error, rest) = match closing(inner) {
        Some(end) => (&inner[..end], &inner[end + 1..]),
        None => (inner.lines().next().unwrap_or_default(), ""),
    };
    let error = if FETCH_FAILED.contains(&error) {
        "the server could not be reached, or it does not accept requests from this page (CORS)"
    } else {
        error
    };
    Cow::Owned(format!("{}{error}{}", &message[..start], readable(rest)))
}

/// Where the parenthesis open before `text` closes, if it does on the
/// first line.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 1;
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_messages_pass_unchanged() {
        let message = "Could not send it: connection refused (os error 111)";
        assert!(matches!(readable(message), Cow::Borrowed(m) if m == message));
    }

    #[test]
    fn stack_traces_go() {
        let message = "Could not open it: JsValue(SyntaxError: bad\nSyntaxError: bad\n    \
                       at f (http://x/caelum_web.js:1:2)\n    at g (http://x/a.wasm:3:4))";
        assert_eq!(readable(message), "Could not open it: SyntaxError: bad");
    }

    #[test]
    fn failed_fetches_say_what_may_be_wrong() {
        let message = "Could not upload a.png: error sending request: JsValue(TypeError: \
                       Failed to fetch\nTypeError: Failed to fetch\n    at __wbg_fetch (x.js:1:2))";
        assert_eq!(
            readable(message),
            "Could not upload a.png: error sending request: the server could not be reached, \
             or it does not accept requests from this page (CORS)"
        );
    }

    #[test]
    fn one_line_errors_keep_what_follows() {
        let message = "first: JsValue(Error: a) then: JsValue(Error: b)";
        assert_eq!(readable(message), "first: Error: a then: Error: b");
    }
}
