//! A conservative token estimate for GPT-Live's text limits.
//!
//! GPT-Live counts its limits in tokens: 500 per context append, 16,384 for instructions and
//! 8,192 for the startup history. The crate ships no tokenizer, so these limits are checked
//! against an estimate that errs high. Measured against `o200k_base`, it overestimates prose,
//! code, identifiers and UUIDs in fifteen languages by 1.0–2.9 times. High-entropy text such
//! as random base64 can still come out under the real count; for an append, the API's
//! nonfatal `error` carrying the append's `client_event_id` is the backstop.

/// Most tokens a `session.*.append` may carry.
pub const APPEND_TOKEN_LIMIT: usize = 500;

/// Most tokens the session instructions may carry.
pub const INSTRUCTIONS_TOKEN_LIMIT: usize = 16_384;

/// Most tokens the startup `input` history may carry, rendered.
pub const INPUT_TOKEN_LIMIT: usize = 8_192;

/// Estimates how many tokens `text` takes, erring high.
///
/// Runs of letters and digits cost a token per four characters for ordinary words, one per
/// three for numbers and all-capital words, and four per five for mixed or camel-case runs
/// and runs without vowels, which tokenize poorly. Punctuation costs one each, other scripts
/// one per character (two for characters outside the Basic Multilingual Plane), and runs of
/// whitespace one per two characters.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{APPEND_TOKEN_LIMIT, estimate_tokens};
///
/// let note = "The painter switched to a dry brush.";
/// assert!(estimate_tokens(note) >= 8);
/// assert!(estimate_tokens(&"word ".repeat(600)) > APPEND_TOKEN_LIMIT);
/// ```
pub fn estimate_tokens(text: &str) -> usize {
    let mut total = 0;
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        if is_word_char(first) {
            let end = rest.find(|c: char| !is_word_char(c)).unwrap_or(rest.len());
            total += word_cost(&rest[..end]);
            rest = &rest[end..];
        } else if first.is_whitespace() {
            let end = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
            let run = rest[..end].chars().count();
            let before_digit = rest[end..].starts_with(|c: char| c.is_ascii_digit());
            total += if run > 1 {
                run.div_ceil(2)
            } else {
                // A lone space joins the next word; before a number, or as a tab or newline,
                // it stands alone.
                usize::from(first != ' ' || before_digit)
            };
            rest = &rest[end..];
        } else {
            total += if first.len_utf8() <= 3 { 1 } else { 2 };
            rest = &rest[first.len_utf8()..];
        }
    }
    total
}

/// Letters and digits that `o200k_base` merges into words: ASCII, Latin extensions, Greek and
/// Cyrillic.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || (matches!(u32::from(c), 0xC0..=0x24F | 0x370..=0x4FF) && c.is_alphabetic())
}

fn word_cost(run: &str) -> usize {
    let len = run.chars().count();
    let letters = run.chars().filter(|c| c.is_alphabetic()).count();
    let digits = len - letters;
    let camel =
        run.chars().zip(run.chars().skip(1)).any(|(a, b)| a.is_lowercase() && b.is_uppercase());
    let without_vowels =
        letters >= 4 && !run.chars().any(|c| !c.is_ascii() || "aeiouyAEIOUY".contains(c));
    if (letters > 0 && digits > 0) || len > 24 || camel || without_vowels {
        (len * 4).div_ceil(5)
    } else if digits > 0 || (len > 1 && run.chars().all(char::is_uppercase)) {
        len.div_ceil(3)
    } else {
        len.div_ceil(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text and its `o200k_base` token count, measured with tiktoken.
    const FIXTURE: &[(&str, usize)] = &[
        (
            "The painter switched to a dry brush and started on the upper left corner of the canvas. Ask the caller whether the delivery address is still 42 Mill Road, Leeds, LS1 4AB, before confirming the order for Thursday.",
            47,
        ),
        (
            "fn main() { let x: Vec<u8> = vec![0x1f, 0x2a]; println!(\"{x:?}\"); } // TODO: handle errors",
            37,
        ),
        (
            "{\"order_id\": \"ord_8f3k2\", \"items\": [{\"sku\": \"A-1003\", \"qty\": 2}], \"total\": 49.95}",
            39,
        ),
        ("https://example.com/api/v1/orders?id=12345&token=abcDEF123ghi#section-2", 23),
        ("3.14159 2718281828 1,234,567.89 +44 20 7946 0958 2026-12-19T10:42:00Z", 41),
        (
            "Die Lieferung kommt voraussichtlich am Donnerstag zwischen neun und zwölf Uhr. Bitte bestätigen Sie die Adresse.",
            20,
        ),
        (
            "La livraison arrivera jeudi entre neuf heures et midi. Veuillez confirmer l'adresse de livraison s'il vous plaît.",
            23,
        ),
        (
            "El pedido llegará el jueves entre las nueve y el mediodía. ¿Puede confirmar la dirección, por favor?",
            23,
        ),
        ("ご注文の商品は木曜日の午前九時から正午の間にお届けします。住所をご確認ください。", 26),
        ("您的订单将于星期四上午九点到中午之间送达。请确认您的地址。", 21),
        (
            "주문하신 상품은 목요일 오전 9시에서 정오 사이에 도착할 예정입니다. 주소를 확인해 주세요.",
            29,
        ),
        ("आपका ऑर्डर गुरुवार को सुबह नौ बजे से दोपहर के बीच पहुंचेगा। कृपया पता पुष्टि करें।", 27),
        ("سيصل طلبك يوم الخميس بين الساعة التاسعة والظهر. يرجى تأكيد العنوان.", 20),
        (
            "Ваш заказ будет доставлен в четверг с девяти утра до полудня. Пожалуйста, подтвердите адрес.",
            25,
        ),
        ("Great job 🎉🎉 see you soon 👋🏽 ✅ 🚀🔥", 17),
        (
            "00000000-0000-0000-0000-000000000001 00000000-0000-0000-0000-000000001ef0 00000000-0000-0000-0000-000000003ddf",
            55,
        ),
        (
            "c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfe",
            83,
        ),
        ("call_8fKq2LmZ0xR7 resp_01JZ9Q4W7YH3T2 live_aB3_dE9-xY7zQ", 40),
        (
            "URGENT: DO NOT SHIP ORDER ORD-77812 UNTIL PAYMENT CLEARS. CONTACT ACCOUNTS PAYABLE IMMEDIATELY.",
            30,
        ),
        (
            "!!! ??? ... --- *** ### $$$ %%% &&& ((( ))) [[[ ]]] {{{ }}} <<< >>> ::: ;;; ''' \"\"\"",
            27,
        ),
        ("a    b\n\n\n c\t\td   \n  e", 10),
        ("คำสั่งซื้อของคุณจะมาถึงในวันพฤหัสบดีระหว่างเก้าโมงเช้าถึงเที่ยง", 29),
        ("Đơn hàng của bạn sẽ đến vào thứ Năm từ chín giờ sáng đến trưa.", 20),
        ("Résumé naïve café coöperate façade jalapeño über Zürich Ångström", 16),
    ];

    #[test]
    fn the_estimate_never_falls_under_the_tokenizer_fixture() {
        for (text, tokens) in FIXTURE {
            let estimate = estimate_tokens(text);
            assert!(estimate >= *tokens, "{estimate} < {tokens} for {text:?}");
            assert!(estimate <= tokens * 3 + 3, "{estimate} far above {tokens} for {text:?}");
        }
    }

    #[test]
    fn english_prose_near_the_limit_still_fits() {
        // Twenty-two of these sentences are 309 o200k tokens and fit in one append.
        let sentence =
            "Your order shipped yesterday and should arrive on Friday between nine and noon. ";
        assert_eq!(estimate_tokens(&sentence.repeat(3)), 66);
        assert!(estimate_tokens(&sentence.repeat(22)) <= APPEND_TOKEN_LIMIT);
        assert!(estimate_tokens(&sentence.repeat(23)) > APPEND_TOKEN_LIMIT);
        assert_eq!(estimate_tokens(""), 0);
    }
}
