/// Model name without a snapshot date (`-2024-08-06`, `-20250929`, `@20251101`).
pub(super) fn without_date(name: &str) -> Option<&str> {
    let num = |s: &str, n: usize| -> Option<u32> {
        (s.len() == n && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
    };
    let is_date = |y: &str, m: &str, d: &str| {
        num(y, 4).is_some()
            && matches!(num(m, 2), Some(1..=12))
            && matches!(num(d, 2), Some(1..=31))
    };
    if let Some((base, date)) = name.rsplit_once(['-', '@'])
        && let (Some(y), Some(m), Some(d)) = (date.get(..4), date.get(4..6), date.get(6..))
        && is_date(y, m, d)
    {
        return Some(base);
    }
    let (rest, dd) = name.rsplit_once('-')?;
    let (rest, mm) = rest.rsplit_once('-')?;
    let (base, yyyy) = rest.rsplit_once('-')?;
    is_date(yyyy, mm, dd).then_some(base)
}

/// The Anthropic model in a Bedrock model ID, which a Converse path names: `anthropic.claude-sonnet-4-5-20250929-v1:0`
/// or, for a cross-region profile, `us.anthropic.claude-opus-4-6-v1:0`. None for any other ID.
pub(super) fn from_bedrock(id: &str) -> Option<&str> {
    let (geo, model) = id.split_once("anthropic.")?;
    if !(geo.is_empty()
        || geo
            .strip_suffix('.')
            .is_some_and(|g| !g.is_empty() && !g.contains('.')))
    {
        return None;
    }
    let version = |v: &str| {
        v.split(':')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    match model.rsplit_once("-v") {
        Some((base, v)) if version(v) => Some(base),
        _ => Some(model),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bedrock_id_names_its_anthropic_model() {
        for (id, model) in [
            (
                "anthropic.claude-sonnet-4-5-20250929-v1:0",
                Some("claude-sonnet-4-5-20250929"),
            ),
            ("us.anthropic.claude-opus-4-6-v1:0", Some("claude-opus-4-6")),
            (
                "global.anthropic.claude-haiku-4-5-20251001-v1:0",
                Some("claude-haiku-4-5-20251001"),
            ),
            (
                "us-gov.anthropic.claude-3-haiku-20240307-v1",
                Some("claude-3-haiku-20240307"),
            ),
            ("anthropic.claude-sonnet-5", Some("claude-sonnet-5")),
            ("meta.llama3-70b-instruct-v1:0", None),
            ("a.b.anthropic.claude-sonnet-5-v1:0", None),
            ("claude-sonnet-4-5", None),
        ] {
            assert_eq!(from_bedrock(id), model, "{id}");
        }
    }
}
