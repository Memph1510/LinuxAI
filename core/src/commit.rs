//! Does this click, field or key commit the human to something? (Dec 21, item 11 of the restriction sort.)
//!
//! The browser used to ask the human the first time the AI clicked or typed on each site. The human chose instead to
//! let the AI browse, search, fill and click freely, and to stop at the point where it would commit him: paying,
//! ordering or entering a card, signing in or up, accepting terms, sending or posting, booking or accepting, deleting,
//! and anything that submits a form when it can't tell what the form does.
//!
//! Some stops are hard (`Commit::hard`): they need the human's OK every time, and "always" doesn't cover them. The rest
//! stop the first time per site, and "always" covers that site, as before.
//!
//! The page describes the element (`DESCRIBE_JS`); this module decides from the description alone, so it is tested
//! without a browser. Page text is outside information: it only ever makes the AI stop sooner, never go further.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// Pays, orders, subscribes, donates or moves money.
    Pays,
    /// Types into a card, bank or security-code field.
    Card,
    /// Types into a password field.
    Password,
    /// Submits a sign-in.
    SignsIn,
    /// Creates an account.
    SignsUp,
    /// Accepts terms or gives consent.
    Terms,
    /// Sends a message or posts something on the site.
    Sends,
    /// Books, reserves, confirms, accepts, bids or applies.
    Books,
    /// Deletes or cancels something that stays.
    Deletes,
    /// Submits a form it can't tell the purpose of.
    Unsure,
}

impl Commit {
    pub fn name(self) -> &'static str {
        match self {
            Commit::Pays => "pays",
            Commit::Card => "card",
            Commit::Password => "password",
            Commit::SignsIn => "signs_in",
            Commit::SignsUp => "signs_up",
            Commit::Terms => "terms",
            Commit::Sends => "sends",
            Commit::Books => "books",
            Commit::Deletes => "deletes",
            Commit::Unsure => "unsure",
        }
    }

    /// What it would do, for the human: "would pay or place an order".
    pub fn says(self) -> &'static str {
        match self {
            Commit::Pays => "would pay or place an order",
            Commit::Card => "is a card or bank field",
            Commit::Password => "is a password field",
            Commit::SignsIn => "would sign in",
            Commit::SignsUp => "would create an account",
            Commit::Terms => "would accept terms",
            Commit::Sends => "would send or post something",
            Commit::Books => "would book, confirm or accept something",
            Commit::Deletes => "would delete or cancel something",
            Commit::Unsure => "submits a form and it isn't clear what it does",
        }
    }

    pub fn from_name(n: &str) -> Option<Commit> {
        [Commit::Pays, Commit::Card, Commit::Password, Commit::SignsIn, Commit::SignsUp, Commit::Terms, Commit::Sends,
         Commit::Books, Commit::Deletes, Commit::Unsure].into_iter().find(|c| c.name() == n)
    }

    /// Asked about every time; a standing "always" doesn't cover it.
    pub fn hard(self) -> bool {
        matches!(self, Commit::Pays | Commit::Card | Commit::Password | Commit::SignsIn | Commit::SignsUp | Commit::Terms)
    }
}

/// Describes the element an op acts on: `({pick})` is the element (or null), `enter` whether the op submits.
pub const DESCRIBE_JS: &str = r#"((e, enter) => {
  if (!e) return null;
  const lab = x => ((x.labels && x.labels[0] && x.labels[0].innerText) || x.getAttribute('aria-label') || x.title || x.value ||
                    x.placeholder || x.innerText || x.alt || '').trim().slice(0, 120);
  const tag = e.tagName.toLowerCase();
  const type = (e.getAttribute('type') || '').toLowerCase();
  const form = e.form || e.closest('form');
  const isSubmitButton = (tag === 'button' && (type === '' || type === 'submit')) || (tag === 'input' && (type === 'submit' || type === 'image'));
  const href = tag === 'a' ? (e.getAttribute('href') || '') : '';
  const submits = form ? [...form.querySelectorAll('button:not([type]), button[type=submit], input[type=submit], input[type=image]')].map(lab) : [];
  return {
    tag, type, label: lab(e), name: e.name || '', id: e.id || '', autocomplete: (e.getAttribute('autocomplete') || '').toLowerCase(),
    link: tag === 'a' && href !== '' && !href.startsWith('#') && !href.toLowerCase().startsWith('javascript:'),
    in_form: !!form, submit: !!form && (isSubmitButton || (enter && tag !== 'textarea')),
    form_submits: submits, form_password: !!(form && form.querySelector('input[type=password]')),
    form_search: !!(form && (form.getAttribute('role') === 'search' || form.querySelector('input[type=search]'))),
    url: location.href
  };
})"#;

fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn has(w: &[String], word: &str) -> bool {
    w.iter().any(|x| x == word)
}

fn phrase(w: &[String], p: &str) -> bool {
    let p: Vec<&str> = p.split(' ').collect();
    w.windows(p.len()).any(|win| win.iter().zip(&p).all(|(a, b)| a == b))
}

/// What a button or control's words commit to, if anything.
fn by_words(text: &str) -> Option<Commit> {
    let w = words(text);
    let any = |list: &[&str]| list.iter().any(|x| if x.contains(' ') { phrase(&w, x) } else { has(&w, x) });
    if any(&["history", "status", "track", "tracking", "details", "receipt", "receipts"]) && any(&["order", "orders", "payment", "payments"]) {
        return None; // looking at past orders, not making one
    }
    if any(&["pay", "purchase", "buy", "checkout", "check out", "order", "donate", "subscribe", "upgrade", "renew", "tip",
             "transfer", "send money", "add payment", "complete purchase", "confirm payment", "place order"]) {
        return Some(Commit::Pays);
    }
    if any(&["agree", "i accept", "accept terms", "accept all", "consent", "accept and continue"]) {
        return Some(Commit::Terms);
    }
    if any(&["sign up", "signup", "register", "create account", "create an account", "join"]) {
        return Some(Commit::SignsUp);
    }
    if any(&["sign in", "signin", "log in", "login", "logon", "log on"]) {
        return Some(Commit::SignsIn);
    }
    if any(&["delete", "remove account", "close account", "unsubscribe"])
        || (has(&w, "cancel") && any(&["subscription", "order", "account", "membership", "booking", "reservation", "plan", "load"])) {
        return Some(Commit::Deletes);
    }
    if any(&["send", "post", "publish", "tweet", "reply", "comment", "share", "message", "submit review", "repost"]) {
        return Some(Commit::Sends);
    }
    let filters = any(&["filter", "filters", "coupon", "code", "promo", "discount"]);
    if any(&["book", "reserve", "confirm", "accept", "claim", "bid", "rsvp", "schedule", "enroll", "enrol"]) || (has(&w, "apply") && !filters) {
        return Some(Commit::Books);
    }
    None
}

/// Words on a submit button that only look things up or move through steps.
fn harmless_submit(text: &str) -> bool {
    let w = words(text);
    ["search", "find", "go", "filter", "filters", "sort", "refine", "show", "view", "next", "previous", "prev", "back", "more",
     "load", "continue", "update", "results", "lookup", "look", "check", "calculate", "estimate", "quote", "compare", "add", "cart"]
        .iter().any(|x| has(&w, x))
}

/// Is this a page where money changes hands (so a button it can't read is treated as paying)?
fn payment_page(url: &str) -> bool {
    let path = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path = path.split_once('/').map(|(_, p)| p).unwrap_or("").to_lowercase();
    let w = words(&path);
    ["checkout", "payment", "payments", "billing", "pay", "purchase"].iter().any(|x| has(&w, x))
}

/// Does acting on this element commit the human? `typing` is a `type` op (the field itself matters); `d` is what
/// `DESCRIBE_JS` returned.
pub fn classify(d: &Value, typing: bool) -> Option<Commit> {
    if d.is_null() {
        return None; // nothing found: the op reports that itself
    }
    let s = |k: &str| d[k].as_str().unwrap_or("").to_string();
    let field = format!("{} {} {}", s("name"), s("id"), s("label")).to_lowercase();
    let auto = s("autocomplete");
    if typing || s("tag") == "input" {
        if s("type") == "password" || auto.contains("password") {
            return Some(Commit::Password);
        }
        let fw = words(&field);
        if auto.starts_with("cc-") || auto.contains("card")
            || ["card", "cardnumber", "cvv", "cvc", "csc", "iban", "routing", "expiry", "expiration", "ccnum", "ssn"].iter().any(|x| has(&fw, x))
            || field.contains("card number") || field.contains("security code") || field.contains("account number") {
            return Some(Commit::Card);
        }
    }
    let submit = d["submit"] == true;
    if typing && !submit {
        return None; // filling a field sends nothing until the form is submitted
    }
    // What gets pressed: the button itself, or (Enter in a field) the form's submit buttons.
    let tag = s("tag");
    let own_button = tag == "button" || (tag == "input" && matches!(s("type").as_str(), "submit" | "image" | "button" | "reset"));
    let pressed = if submit && !own_button {
        d["form_submits"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")
    } else {
        s("label")
    };
    if d["link"] == true && !submit {
        // A link only takes the AI to another page; the commitment, if any, is on that page.
        return None;
    }
    let found = by_words(&pressed);
    if submit && d["form_password"] == true {
        // A form with a password in it signs in or creates an account, whatever its button says.
        return Some(found.filter(|c| *c == Commit::SignsUp).unwrap_or(Commit::SignsIn));
    }
    if let Some(c) = found {
        return Some(c);
    }
    if payment_page(&s("url")) && (submit || own_button) && !harmless_submit(&pressed) {
        return Some(Commit::Pays);
    }
    let searchy = d["form_search"] == true || s("name") == "q" || has(&words(&field), "search");
    if submit && !searchy && !harmless_submit(&pressed) {
        return Some(Commit::Unsure);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn button(label: &str) -> Value {
        json!({"tag": "button", "type": "submit", "label": label, "in_form": true, "submit": true, "form_submits": [label], "url": "https://shop.example/p/1"})
    }

    #[test]
    fn it_stops_where_the_human_would_be_committed() {
        for (label, want) in [("Place order", Commit::Pays), ("Buy now", Commit::Pays), ("Pay $45.00", Commit::Pays),
                              ("Subscribe", Commit::Pays), ("I agree to the Terms", Commit::Terms), ("Accept all", Commit::Terms),
                              ("Create account", Commit::SignsUp), ("Sign in", Commit::SignsIn), ("Send", Commit::Sends),
                              ("Post reply", Commit::Sends), ("Book now", Commit::Books), ("Accept load", Commit::Books),
                              ("Delete", Commit::Deletes), ("Cancel subscription", Commit::Deletes), ("Submit", Commit::Unsure), ("", Commit::Unsure)] {
            assert_eq!(classify(&button(label), false), Some(want), "{label}");
        }
        for (want, hard) in [(Commit::Pays, true), (Commit::Terms, true), (Commit::SignsIn, true), (Commit::Sends, false), (Commit::Unsure, false)] {
            assert_eq!(want.hard(), hard, "{want:?}");
            assert_eq!(Commit::from_name(want.name()), Some(want));
        }
    }

    #[test]
    fn browsing_searching_and_filling_go_ahead() {
        for label in ["Search", "Find loads", "Next", "Add to cart", "Apply filters", "Continue", "Show more"] {
            assert_eq!(classify(&button(label), false), None, "{label}");
        }
        // Links, plain buttons outside forms, "order history", typing into a search box.
        assert_eq!(classify(&json!({"tag": "a", "label": "Sign in", "link": true, "submit": false}), false), None);
        assert_eq!(classify(&json!({"tag": "a", "label": "Your order history", "link": true}), false), None);
        assert_eq!(classify(&json!({"tag": "button", "type": "button", "label": "Open menu", "submit": false}), false), None);
        assert_eq!(classify(&json!({"tag": "button", "label": "Order history", "submit": false}), false), None);
        assert_eq!(classify(&json!({"tag": "input", "type": "text", "label": "Search lanes", "submit": false}), true), None);
        // Enter in a search form.
        let d = json!({"tag": "input", "type": "search", "label": "Search", "submit": true, "form_search": true, "form_submits": []});
        assert_eq!(classify(&d, true), None);
    }

    #[test]
    fn card_and_password_fields_stop_before_typing() {
        assert_eq!(classify(&json!({"tag": "input", "type": "password", "label": "Password"}), true), Some(Commit::Password));
        assert_eq!(classify(&json!({"tag": "input", "type": "text", "autocomplete": "cc-number", "label": ""}), true), Some(Commit::Card));
        assert_eq!(classify(&json!({"tag": "input", "type": "tel", "name": "cvv", "label": "CVV"}), true), Some(Commit::Card));
        assert_eq!(classify(&json!({"tag": "input", "type": "text", "label": "Card number"}), true), Some(Commit::Card));
        // Enter in a field submits its form: the form's button decides.
        let d = json!({"tag": "input", "type": "text", "label": "Note", "submit": true, "form_submits": ["Send message"]});
        assert_eq!(classify(&d, true), Some(Commit::Sends));
        // A form with a password in it signs in, whatever the button says.
        let d = json!({"tag": "button", "type": "submit", "label": "Continue", "submit": true, "form_submits": ["Continue"], "form_password": true});
        assert_eq!(classify(&d, false), Some(Commit::SignsIn));
    }

    #[test]
    fn on_a_payment_page_an_unclear_button_pays() {
        let d = json!({"tag": "button", "type": "button", "label": "✓", "submit": false, "url": "https://shop.example/checkout/step3"});
        assert_eq!(classify(&d, false), Some(Commit::Pays));
        let d = json!({"tag": "button", "type": "submit", "label": "Continue to shipping", "submit": true, "form_submits": ["Continue to shipping"],
                       "url": "https://shop.example/checkout"});
        assert_eq!(classify(&d, false), None);
    }
}
