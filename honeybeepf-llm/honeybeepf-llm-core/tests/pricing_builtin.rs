mod common;

use common::{CallExt, MISSING, UNKNOWN, UNSUPPORTED, call, total};
use honeybeepf_llm_core::pricing::PriceTable;
use honeybeepf_llm_core::types::ModalityTokens;

const NOV_21: u32 = 20_778; // 2026-11-21
const NOV_30: u32 = 20_787; // 2026-11-30
const DEC_31: u32 = 20_818; // 2026-12-31

#[test]
fn test_builtin_prices_match_the_pricing_pages() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let providers: Vec<_> = table
        .sources()
        .iter()
        .map(|s| s.provider.as_str())
        .collect();
    assert_eq!(providers, ["anthropic", "openai", "gemini"]);
    // Opus 5.5 fast in the US: (10000×$4 + 500×$5 + 1500×$8 + 2000×$20) × 2 × 1.1.
    let opus = call("claude-opus-5-5", 12000, 2000).write(2000).long(1500);
    // Fable 5.2: 4000×$8 + 4000×$0.20 + 1000×$10 + 1000×$16 + 2000×$40.
    let fable = || {
        call("claude-fable-5-2", 10000, 2000)
            .read(4000)
            .write(2000)
            .long(1000)
    };
    let million = |model: &str| call(model, 1_000_000, 0);
    let sol = || call("gpt-5.6-sol", 100_000, 0);
    let terra = || call("gpt-6.1-terra", 10000, 2000);
    let terra_long = || {
        call("gpt-6.1-terra", 300_000, 1000)
            .read(100_000)
            .write(50_000)
            .long(20_000)
    };
    #[rustfmt::skip]
    let cases = [
        (NOV_30, opus.speed("fast").geo("us"), Ok(0.2079)),
        (NOV_30, fable(), Ok(0.1388)),
        (NOV_30, fable().speed("fast").geo("us"), Ok(0.30536)),
        (NOV_30, million("claude-mythos-5-2").speed("fast"), Ok(16.0)),
        (NOV_30, million("claude-mythos-5-1").geo("us"), Ok(11.0)),
        (NOV_30, call("claude-mythos-5", 0, 1_000_000), Ok(50.0)),
        // OpenAI prompt caching guide: 1000 plain, 4000 read, 3000 30m and 4000 12h writes.
        (NOV_30, call("gpt-6.1-sol", 12000, 500).read(4000).write(7000).long(4000), Ok(0.0349)),
        // Fast tier long context: 300000×$8 + 1000×$30.
        (NOV_30, call("gpt-6.1-sol", 300_000, 1000).tier("priority"), Ok(2.43)),
        // GPT-6.1 Terra: 10000×$1 + 2000×$5, Flex half, Fast double.
        (NOV_30, terra(), Ok(0.02)),
        (NOV_30, terra().tier("flex"), Ok(0.01)),
        (NOV_30, terra().tier("priority"), Ok(0.04)),
        // Long context: 150000×$2 + 100000×$0.10 + 30000×$2.50 + 20000×$5 + 1000×$7.50,
        // Flex half, Fast double.
        (NOV_30, terra_long(), Ok(0.4925)),
        (NOV_30, terra_long().tier("flex"), Ok(0.24625)),
        (NOV_30, terra_long().tier("priority"), Ok(0.985)),
        // Haiku 5.5 above 100k in the US: 100001×$0.50×1.1.
        (NOV_30, call("claude-haiku-5-5", 100_001, 0).geo("us"), Ok(0.05500055)),
        // Gemini 2.5 Pro above 200k: 110000×$2.50 + 100000×$0.25 + 4000×$15.
        (NOV_30, call("gemini-2.5-pro", 210_000, 4000).read(100_000), Ok(0.36)),
        (NOV_30, million("claude-sonnet-4-5-20250929"), Ok(3.0)),
        // A Bedrock Converse call names the model by its Bedrock ID: priced as Anthropic's own API.
        (NOV_30, million("anthropic.claude-sonnet-4-5-20250929-v1:0"), Ok(3.0)),
        (NOV_30, million("us.anthropic.claude-opus-4-6-v1:0"), Ok(5.0)),
        (NOV_30, million("meta.llama3-70b-instruct-v1:0"), UNKNOWN),
        (NOV_30, million("gpt-4o-2024-05-13").tier("priority"), Ok(8.75)),
        (NOV_30, million("gemini-4-argon"), Ok(2.0)),
        (NOV_30 + 1, million("gemini-4-argon"), Ok(4.0)),
        (NOV_30, million("gemini-4-carbon"), Ok(2.0)),
        (NOV_30, million("gemini-4-hydrogen"), Ok(1.5)),
        // 10000 input of which 4000 cached, 2000 output: 6000×$1.50 + 4000×$0.075 + 2000×$7.50.
        (NOV_30, call("gemini-4-hydrogen", 10000, 2000).read(4000), Ok(0.0243)),
        (NOV_30, million("gemini-helium"), Ok(1.5)),
        // Same rates as Hydrogen: 6000×$1.50 + 4000×$0.075 + 2000×$7.50.
        (NOV_30, call("gemini-helium", 10000, 2000).read(4000), Ok(0.0243)),
        (NOV_30 + 1, million("gemini-4-carbon"), Ok(4.0)),
        (NOV_30, million("gemini-decision-1"), Ok(0.1)),
        (NOV_30, million("gemini-decision-2"), Ok(0.1)),
        // Off the Gemini API, still sold on Vertex AI: 6000×$1.50 + 4000×$0.15, then 2000×$9 and 2000×$7.50.
        (DEC_31 + 1, call("gemini-3.5-flash", 10000, 2000).read(4000), Ok(0.0276)),
        (DEC_31 + 1, call("gemini-3.7-flash", 10000, 2000).read(4000), Ok(0.0246)),
        // GPT-6.2: 10000×$8 + 4000×$0.40 + 2000×$40 for Astra; Sol long context 300000×$4 + 1000×$15,
        // and Fast (priority) doubles both.
        (NOV_30, call("gpt-6.2-astra", 14000, 2000).read(4000), Ok(0.1616)),
        (NOV_30, call("gpt-6.2-astra", 14000, 2000).read(4000).tier("priority"), Ok(0.3232)),
        (NOV_30, call("gpt-6.2-sol", 300_000, 1000), Ok(1.215)),
        (NOV_30, call("gpt-6.2-sol", 300_000, 1000).tier("priority"), Ok(2.43)),
        // Gemini 4 Neon: 6000×$3 + 4000×$0.15 + 2000×$15.
        (NOV_30, call("gemini-4-neon", 10000, 2000).read(4000), Ok(0.0486)),
        // 10000 input of which 4000 cached, 2000 output: 6000×$2 + 4000×$0.10 + 2000×$10.
        (NOV_30, call("gemini-4-carbon", 10000, 2000).read(4000), Ok(0.0324)),
        // The gpt-5.6-sol promotion, first "through November 21", was extended through the 30th.
        (NOV_21, sol(), Ok(0.4)),
        (NOV_30, sol(), Ok(0.4)),
        (NOV_30, sol().tier("flex"), Ok(0.2)),
        // After it, the list prices: 100000×$5, half on Flex, twice on Fast; over 272K, 300000×$10 + 1000×$45.
        (NOV_30 + 1, sol(), Ok(0.5)),
        (NOV_30 + 1, sol().tier("flex"), Ok(0.25)),
        (NOV_30 + 1, sol().tier("priority"), Ok(1.0)),
        (NOV_30 + 1, call("gpt-5.6-sol", 300_000, 1000), Ok(3.045)),
        // US inference is 1.1x from Claude 4.6 on; earlier models reject the setting.
        (NOV_30, million("claude-sonnet-4-6").geo("us"), Ok(3.3)),
        (NOV_30, million("claude-sonnet-4-5-20250929").geo("us"), UNSUPPORTED),
        // Fast has no long-context price for gpt-5.5, and gpt-5 charges nothing extra for a cache write.
        (NOV_30, call("gpt-5.5", 300_000, 0).tier("priority"), MISSING),
        (NOV_30, call("gpt-5", 1000, 0).write(100), Ok(0.00125)),
        (NOV_30, call("claude-3-opus-20240229", 1000, 10), UNKNOWN),
        (NOV_30, call("gpt-4-turbo-2024-04-09", 10000, 1000), Ok(0.13)),
        (NOV_30, call("gpt-4-0613", 1000, 1000), Ok(0.09)),
        (NOV_30, million("gpt-3.5-turbo-0125"), Ok(0.5)),
        // A four-digit suffix is not a date, so an unlisted snapshot stays unknown.
        (NOV_30, million("gpt-3.5-turbo-1106"), UNKNOWN),
        // These models have no cached-input price and no Flex tier.
        (NOV_30, call("gpt-3.5-turbo", 1000, 0).read(500), MISSING),
        (NOV_30, million("gpt-4-0613").tier("flex"), UNSUPPORTED),
        // OpenAI special text models (added 2026-11-03). Codex Fast is the `priority` tier.
        (NOV_30, million("gpt-5.3-codex"), Ok(1.75)),
        (NOV_30, million("gpt-5.3-codex-2026-10-30"), Ok(1.75)),
        (NOV_30, call("gpt-5.3-codex", 10000, 2000).read(4000), Ok(0.0392)),
        (NOV_30, million("gpt-5.3-codex").tier("fast"), Ok(3.5)),
        (NOV_30, million("gpt-5.3-codex").tier("priority"), Ok(3.5)),
        (NOV_30, million("chat-latest"), Ok(5.0)),
        (NOV_30, million("gpt-5-search-api"), Ok(1.25)),
        // Embeddings: input tokens only, no output or cached-input price.
        (NOV_30, million("text-embedding-3-small"), Ok(0.02)),
        (NOV_30, million("text-embedding-3-large"), Ok(0.13)),
        (NOV_30, million("text-embedding-ada-002"), Ok(0.1)),
        (NOV_30, call("text-embedding-3-small", 1000, 0), Ok(0.00002)),
    ];
    for (day, call, want) in cases {
        assert_eq!(table.cost_on(&call, day).map(total), want, "{call:?}");
    }
}

#[test]
fn a_cache_write_never_makes_a_priced_call_unpriced_or_cheaper() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let raw: serde_json::Value =
        serde_json::from_str(include_str!("../src/prices.json")).expect("JSON");
    // Claude, and OpenAI from GPT-5.6 on, charge more for a write than for plain input.
    let charges = |provider: &str, model: &str| {
        let version = model
            .strip_prefix("gpt-")
            .and_then(|m| m.split('-').next()?.parse::<f64>().ok());
        provider == "anthropic" || version.is_some_and(|v| v >= 5.6)
    };
    for provider in raw["providers"].as_array().expect("providers") {
        let name = provider["name"].as_str().expect("name");
        for (model, rates) in provider["models"].as_object().expect("models") {
            let listed = rates.get("cache_write").is_some();
            assert!(listed || !charges(name, model), "{model} needs cache_write");
            for (tier, prompt) in ["standard", "flex", "priority"]
                .into_iter()
                .flat_map(|tier| [(tier, 1000), (tier, 300_000)])
            {
                let plain = call(model, prompt, 0).tier(tier);
                let Ok(plain) = table.cost_on(&plain, DEC_31).map(total) else {
                    continue;
                };
                let written = call(model, prompt, 0).tier(tier).write(500);
                let written = table.cost_on(&written, DEC_31).map(total);
                // Dearer only where the model lists a write price, in every tier and above the threshold too.
                let dearer = written.map(|usd| usd > plain);
                assert_eq!(dearer, Ok(listed), "{model} {tier} {prompt}");
                assert!(written.is_ok_and(|usd| usd >= plain), "{model} {tier}");
            }
        }
    }
}

#[test]
fn gpt_6_3_astra_has_the_gpt_6_2_astra_prices() {
    let table = PriceTable::builtin().expect("built-in table loads");
    // 10000×$8 + 4000×$0.40 + 2000×$40; Fast doubles it; long context 300000×$16 + 1000×$60; no Flex.
    for (call, want) in [
        (call("gpt-6.3-astra", 14000, 2000).read(4000), Ok(0.1616)),
        (
            call("gpt-6.3-astra", 14000, 2000)
                .read(4000)
                .tier("priority"),
            Ok(0.3232),
        ),
        (call("gpt-6.3-astra", 300_000, 1000), Ok(4.86)),
        (call("gpt-6.3-astra", 1000, 0).tier("flex"), UNSUPPORTED),
    ] {
        assert_eq!(table.cost_on(&call, DEC_31).map(total), want, "{call:?}");
    }
}

#[test]
fn claude_5_6_has_the_5_5_prices_on_every_platform_id() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let million = |model: &str| call(model, 1_000_000, 0);
    #[rustfmt::skip]
    let cases = [
        // 10000×$4 + 500×$5 + 1500×$8 + 2000×$20; Fast (Google Cloud only) doubles it, US adds 1.1×.
        (call("claude-opus-5-6", 12000, 2000).write(2000).long(1500), Ok(0.0945)),
        (call("claude-opus-5-6", 12000, 2000).write(2000).long(1500).speed("fast").geo("us"), Ok(0.2079)),
        // 6000×$2 + 4000×$0.10 + 2000×$10.
        (call("claude-sonnet-5-6", 10000, 2000).read(4000), Ok(0.0324)),
        (million("claude-sonnet-5-6").geo("us"), Ok(2.2)),
        (million("claude-sonnet-5-6").speed("fast"), UNSUPPORTED),
        // No long-context surcharge from Claude 4.6 on.
        (million("claude-opus-5-6"), Ok(4.0)),
        // Vertex AI and Bedrock IDs.
        (million("claude-opus-5-6@20261221"), Ok(4.0)),
        (million("anthropic.claude-opus-5-6-v1:0"), Ok(4.0)),
        (million("us.anthropic.claude-sonnet-5-6"), Ok(2.0)),
    ];
    for (call, want) in cases {
        assert_eq!(table.cost_on(&call, DEC_31).map(total), want, "{call:?}");
    }
}

// AWS does not say how a Bedrock Messages response spells its model, so every spelling of the request must be priced.
#[test]
fn a_bedrock_messages_model_is_priced_with_and_without_its_prefix() {
    let table = PriceTable::builtin().expect("built-in table loads");
    for prefix in ["", "anthropic.", "us.anthropic.", "global.anthropic."] {
        // 6000×$2 + 4000×$0.20 + 2000×$10.
        let call = call(&format!("{prefix}claude-sonnet-5"), 10000, 2000).read(4000);
        assert_eq!(
            table.cost_on(&call, DEC_31).map(total),
            Ok(0.0328),
            "{call:?}"
        );
    }
}

#[test]
fn a_fine_tuned_model_has_its_base_snapshots_fine_tuning_prices() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let mini = |id: &str| call(id, 1_000_000, 200_000);
    #[rustfmt::skip]
    let cases = [
        // 1M×$0.80 + 0.2M×$3.20, twice the base gpt-4.1-mini (1M×$0.40 + 0.2M×$1.60).
        (mini("ft:gpt-4.1-mini-2025-04-14:acme::BTz2REMH"), Ok(1.44)),
        (mini("gpt-4.1-mini-2025-04-14"), Ok(0.72)),
        // 0.6M×$3 + 0.4M×$0.75 + 0.1M×$12.
        (call("ft:gpt-4.1-2025-04-14:acme:support:9xYz", 1_000_000, 100_000).read(400_000), Ok(3.3)),
        (call("ft:gpt-4o-2024-08-06:acme::id", 1_000_000, 0), Ok(3.75)),
        (call("ft:gpt-4o-mini-2024-07-18:acme::id", 0, 1_000_000), Ok(1.2)),
        // A base snapshot with no fine-tuning price on the page stays unknown, not priced as its base.
        (call("ft:gpt-4.1-nano-2025-04-14:openai::BTz2REMH", 1000, 10), UNKNOWN),
        (call("ft:gpt-4.1-mini-2025-04-14:acme::id", 1000, 10).tier("flex"), UNSUPPORTED),
    ];
    for (call, want) in cases {
        assert_eq!(table.cost_on(&call, DEC_31).map(total), want, "{call:?}");
    }
}

#[test]
fn test_builtin_realtime_and_audio_prices_split_audio_from_text() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let million = |model: &str| call(model, 1_000_000, 0);
    let audio = |tokens| ModalityTokens {
        audio: tokens,
        ..Default::default()
    };
    let video = |tokens| ModalityTokens {
        video: tokens,
        ..Default::default()
    };
    let image = |tokens| ModalityTokens {
        image: tokens,
        ..Default::default()
    };
    let gemini_voice = |model: &str| {
        call(model, 120, 40)
            .in_modalities(audio(100))
            .out_modalities(audio(40))
    };
    // A Realtime voice turn: 250 input (200 audio, 64 of it cached), 80 output (60 audio).
    let voice = |model: &str| {
        call(model, 250, 80)
            .in_modalities(audio(200))
            .read(64)
            .read_modalities(audio(64))
            .out_modalities(audio(60))
    };
    #[rustfmt::skip]
    let cases = [
        // Realtime mini, a voice turn: uncached 136 audio ×$10 + 50 text ×$0.60, cached 64 audio ×$0.30,
        // output 60 audio ×$20 + 20 text ×$2.40.
        (NOV_30, voice("gpt-realtime-mini"), Ok(0.0026572)),
        (NOV_30, voice("gpt-realtime-2.1-mini"), Ok(0.0026572)),
        // gpt-realtime-2, the same turn: 136×$32 + 50×$4 + 64×$0.40 + 60×$64 + 20×$24.
        (NOV_30, voice("gpt-realtime-2"), Ok(0.0088976)),
        (NOV_30, million("gpt-realtime-2025-08-28"), Ok(4.0)),
        (NOV_30, call("gpt-realtime-1.5", 0, 1_000_000), Ok(16.0)),
        // Chat Completions audio: 1M audio input ×$32; gpt-audio has no cached-input price.
        (NOV_30, million("gpt-audio").in_modalities(audio(1_000_000)), Ok(32.0)),
        (NOV_30, call("gpt-audio-mini", 1000, 0).read(500), MISSING),
        // A Gemini Live voice turn, 120 input (100 audio), 40 audio output: 100×$3 + 20×$0.75 + 40×$12.
        (NOV_30, gemini_voice("gemini-3.8-live"), Ok(0.000795)),
        (NOV_30, gemini_voice("gemini-3.8-live-extended-thinking"), Ok(0.000795)),
        (NOV_30, gemini_voice("gemini-4-live"), Ok(0.000795)),
        (NOV_30, gemini_voice("gemini-live-1"), Ok(0.000795)),
        // Live Translate is priced for audio only: 18000×$3.50 + 42000×$21. Text tokens have no price.
        (NOV_30, call("gemini-4-live-translate", 18000, 42000).in_modalities(audio(18000)).out_modalities(audio(42000)), Ok(0.945)),
        (NOV_30, call("gemini-3.5-live-translate-preview", 18000, 42000).in_modalities(audio(18000)).out_modalities(audio(42000)), Ok(0.945)),
        (NOV_30, call("gemini-4-live-translate", 1000, 0), MISSING),
        // Transcribe is priced for audio input and text output: 60000×$1.25 + 2000×$7.50, live 60000×$2.50 + 2000×$15.
        (DEC_31, call("gemini-transcribe-1", 60000, 2000).in_modalities(audio(60000)), Ok(0.09)),
        (DEC_31, call("gemini-transcribe-live-1", 60000, 2000).in_modalities(audio(60000)), Ok(0.18)),
        (DEC_31, call("gemini-transcribe-1", 1000, 100), MISSING),
        // Text-to-speech answers in audio only, so a speech answer costs the same with or without its modality
        // split: 200×$0.50 + 5000×$9, and twice that from January 1, 2027.
        (DEC_31, call("gemini-3.8-flash-tts", 200, 5000).out_modalities(audio(5000)), Ok(0.0451)),
        (DEC_31, call("gemini-3.8-flash-tts", 200, 5000), Ok(0.0451)),
        (DEC_31 + 1, call("gemini-3.8-flash-tts", 200, 5000).out_modalities(audio(5000)), Ok(0.0902)),
        (DEC_31, call("gemini-3.8-flash-lite-tts", 200, 5000).out_modalities(audio(5000)), Ok(0.0301)),
        (DEC_31 + 1, call("gemini-3.8-flash-lite-tts", 200, 5000).out_modalities(audio(5000)), Ok(0.0602)),
        (DEC_31, call("gemini-3.1-flash-tts-preview", 200, 5000).out_modalities(audio(5000)), Ok(0.1002)),
        (DEC_31, call("gemini-2.5-flash-preview-tts", 200, 5000).out_modalities(audio(5000)), Ok(0.0501)),
        (DEC_31, call("gemini-2.5-pro-preview-tts", 200, 5000).out_modalities(audio(5000)), Ok(0.1002)),
        // The 2.5 native-audio preview: 100×$3 + 20×$0.50 + 40×$12.
        (NOV_30, gemini_voice("gemini-2.5-flash-native-audio-preview-12-2025"), Ok(0.00079)),
        (NOV_30, million("gemini-3.1-flash-live-preview").in_modalities(video(1_000_000)), Ok(1.0)),
        // Nano Banana 3: an image prompt and one 1K image (1120 tokens) with a caption,
        // 1000×$1.50 + 100×$7.50 + 1120×$30.
        (DEC_31, call("gemini-nano-banana-3", 1000, 1220).in_modalities(image(258)).out_modalities(image(1120)), Ok(0.03585)),
        // Gemini Live 1 is the first Live model with a cached-input price: 500×$0.75 + 500×$0.0375.
        (NOV_30, call("gemini-live-1", 1000, 0).read(500), Ok(0.00039375)),
        (NOV_30, call("gemini-3.8-live", 1000, 0).read(500), MISSING),
        (NOV_30, million("gemini-robotics-er-2-streaming-preview"), Ok(1.0)),
        (DEC_31 + 1, million("gemini-robotics-er-2-streaming-preview"), Ok(2.0)),
    ];
    for (day, call, want) in cases {
        assert_eq!(table.cost_on(&call, day).map(total), want, "{call:?}");
    }
}

// Omni bills video output apart from text; requests to 1.1 have been served and billed as 1.2 since 2026-12-10.
#[test]
fn gemini_omni_prices_video_output_apart_from_text() {
    let table = PriceTable::builtin().expect("built-in table loads");
    // A 10 s 720p clip (5,792 tokens a second) from a 50-token prompt: 50×$1.50 + 57920×$12.
    let video = ModalityTokens {
        video: 57920,
        ..Default::default()
    };
    let clip = |model: &str| call(model, 50, 57920).out_modalities(video);
    #[rustfmt::skip]
    let cases = [
        (DEC_31, clip("gemini-omni-1.2-flash"), Ok(0.695115)),
        (DEC_31, clip("gemini-omni-1.1-flash"), Ok(0.695115)),
        // Text output: 1000×$1.50 + 100×$9.
        (DEC_31, call("gemini-omni-1.2-flash", 1000, 100), Ok(0.0024)),
    ];
    for (day, call, want) in cases {
        assert_eq!(table.cost_on(&call, day).map(total), want, "{call:?}");
    }
}

#[test]
fn the_table_version_is_the_newest_checked_date_and_a_content_hash() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let newest = table
        .sources()
        .iter()
        .map(|s| s.checked.as_str())
        .max()
        .expect("sources");
    let (date, hash) = table.version().split_once('.').expect("date.hash");
    assert_eq!(date, newest);
    assert!(
        hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "{hash}"
    );
    // Two tables checked on the same day but with different prices get different versions.
    let one = r#"{"providers": [{"name": "p", "source": "s", "checked": "2026-12-14", "models": {"m": {"input": 1, "output": 2}}}]}"#;
    let two = one.replace("\"input\": 1", "\"input\": 3");
    let (a, b) = (
        PriceTable::from_json(one).expect("one"),
        PriceTable::from_json(&two).expect("two"),
    );
    assert!(a.version().starts_with("2026-12-14.") && a.version() != b.version());
    let pinned = r#"{"version": "v1", "providers": []}"#;
    assert_eq!(
        PriceTable::from_json(pinned).expect("loads").version(),
        "v1"
    );
}

#[test]
fn audio_cached_image_and_older_claude_prices_match_the_pricing_pages() {
    let table = PriceTable::builtin().expect("built-in table loads");
    let audio = ModalityTokens {
        audio: 1_000_000,
        ..Default::default()
    };
    let image = ModalityTokens {
        image: 1_000_000,
        ..Default::default()
    };
    for (call, want) in [
        // Gemini Flash bills audio input above text.
        (
            call("gemini-3-flash-preview", 1_000_000, 0).in_modalities(audio),
            Ok(1.0),
        ),
        (
            call("gemini-3.1-flash-lite", 1_000_000, 0).in_modalities(audio),
            Ok(0.5),
        ),
        (
            call("gemini-2.5-flash-lite", 1_000_000, 0).in_modalities(audio),
            Ok(0.3),
        ),
        // A cached Realtime image costs its own cache price, not the text one.
        (
            call("gpt-realtime", 1_000_000, 0)
                .read(1_000_000)
                .read_modalities(image),
            Ok(0.5),
        ),
        (
            call("gpt-realtime-mini", 1_000_000, 0)
                .read(1_000_000)
                .read_modalities(image),
            Ok(0.08),
        ),
        // Claude 4 and 4.1, still served on Vertex AI and Bedrock.
        (call("claude-opus-4-1@20250805", 1_000_000, 0), Ok(15.0)),
        (
            call("anthropic.claude-opus-4-1-20250805-v1:0", 1_000_000, 0),
            Ok(15.0),
        ),
        (call("claude-opus-4@20250514", 1_000_000, 0), Ok(15.0)),
        (call("claude-sonnet-4-20250514", 1_000_000, 0), Ok(3.0)),
    ] {
        assert_eq!(table.cost_on(&call, DEC_31).map(total), want, "{call:?}");
    }
}
