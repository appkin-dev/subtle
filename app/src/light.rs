//! TinyASR uses one language per recognition. A pack may serve several languages.
//! Only the selected speech locales (never translation targets) drive downloads.
use std::io::Read;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use crate::asr::SAMPLE_RATE;
use crate::catalog::{self, Spec};
use crate::languages;
use crate::segmenter::{self, Sentence};

pub const ID: &str = "tinyasr";
const REV: &str = "39021c5372df3d311c9968583c60331e03ab097b";
// The English pack came later. The others did not change: under their old
// revision, hence name, nobody downloads them again.
const EN_REV: &str = "17d480f8b9fba8cce6e46d91e4c66a339df0e00a";
const EN: &str = "en.tzf";
const VAD: &str = "silero_vad.onnx";
const LID: &str = "tinylid.bin";

// Measured against the exact compressed files at their revision. Keep it in the
// local name so an older installation can never load a different format.
pub static PACKS: LazyLock<Vec<Spec>> = LazyLock::new(|| {
    [
        (
            "ar.tzf",
            31288207,
            "5fe1ead077de58c3ad899b9ca8f25bf64797872ca8f8a380d41a8ed927e8cbb4",
        ),
        (
            "bg-sr-hr-bs-sl-mk.tzf",
            36792926,
            "633afa5ce0d5f8395bf340c40d74135e8c688e9039d7a29b2f3793ceb1fe55a9",
        ),
        (
            EN,
            35370459,
            "90099a89382206519d84202a902d818cac6779187932e2b1f4571c48ba314574",
        ),
        (
            "en-es-it-pt.tzf",
            32201841,
            "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
        ),
        (
            "en-ru-uk.tzf",
            33400935,
            "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
        ),
        (
            "fr-de.tzf",
            32274593,
            "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226",
        ),
        (
            "hi-mr-ur.tzf",
            31845599,
            "5f537351717b1770462a9d5b5c073e02a8f861b7610afcf517f7b7127cff3840",
        ),
        (
            "hu-fi-et.tzf",
            37774766,
            "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353",
        ),
        (
            "ja.tzf",
            38764152,
            "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7",
        ),
        (
            "ko.tzf",
            37771646,
            "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0",
        ),
        (
            "nl-sv-no-da-is-af.tzf",
            38278216,
            "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234",
        ),
        (
            "pl-cs-sk.tzf",
            31813790,
            "571550b959e5214de3d8426db75cf108eda63bb532795200c32f0838fbb91849",
        ),
        (
            "ro-sq.tzf",
            36809390,
            "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91",
        ),
        (
            "silero_vad.onnx",
            1936861,
            "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
        ),
        (
            "tinylid.bin",
            3878012,
            "3c5a84e8ef21c8245f07a9fe1f3ea2c0bf1366b2a2db7ecc26668d491ecf8e79",
        ),
        (
            "tr-az.tzf",
            31313514,
            "84120b4649fa4d0d44888ef149d03cac9e4cdfd895d3dd17739f07cc63c85f67",
        ),
        (
            "vi.tzf",
            36794081,
            "3181dd5e2382c447fb09e204b90dd43f5cf93d44dab32ee20bb2b162cee139bb",
        ),
        (
            "zh.tzf",
            37248441,
            "5c381dab6ed388ac485c957835e3fe0d67edaebf00c98163b0666dabab478eea",
        ),
    ]
    .into_iter()
    .map(|(id, size, sha)| {
        let label = match id {
            VAD => "voice detection".into(),
            LID => "language detection".into(),
            _ => id.trim_end_matches(".tzf").to_uppercase(),
        };
        let rev = if id == EN { EN_REV } else { REV };
        Spec {
            id: id.into(),
            name: format!("TinyASR · {label}"),
            role: "light",
            repo: "dkaraush/tinyasr".into(),
            revision: rev.into(),
            file: format!("tiny-{}-{id}.gz", &rev[..8]),
            sha256: sha.into(),
            size,
            about: "",
            ru: "",
            en: "",
            speed: 0,
            source: format!("https://raw.githubusercontent.com/dkaraush/tinyasr/{rev}/models/{id}.gz"),
        }
    })
    .collect()
});

fn spec(id: &str) -> &'static Spec {
    PACKS.iter().find(|s| s.id == id).expect("known TinyASR asset")
}

fn code(locale: &str) -> &str {
    match locale.split('-').next().unwrap_or("") {
        "nb" => "no",
        lang => lang,
    }
}

/// What the recognizer is told: the English pack knows these regions, no other pack any.
fn variant(locale: &str) -> &str {
    match locale {
        "en-US" | "en-CA" | "en-GB" | "en-AU" => locale,
        _ => code(locale),
    }
}

fn pack(locale: &str) -> Result<&'static Spec, String> {
    let lang = code(locale);
    // Two shared packs have English too. Its own makes about a quarter fewer errors.
    if lang == "en" {
        return Ok(spec(EN));
    }
    PACKS
        .iter()
        .find(|s| s.id.strip_suffix(".tzf").is_some_and(|group| group.split('-').any(|l| l == lang)))
        .ok_or_else(|| format!("Light does not support {locale}. Choose another speech language."))
}

pub fn required(chosen: Option<&str>, preferred: &[String]) -> Result<Vec<&'static Spec>, String> {
    let mut files = vec![spec(VAD)];
    if let Some(locale) = languages::spoken(chosen, preferred) {
        files.push(pack(&locale)?);
    } else {
        if preferred.is_empty() {
            return Err("Choose a speech language for Light in Settings.".into());
        }
        files.push(spec(LID));
        for locale in preferred {
            let model = pack(locale)?;
            if !files.iter().any(|s| s.id == model.id) {
                files.push(model);
            }
        }
    }
    Ok(files)
}

pub fn plan(settings: &serde_json::Map<String, serde_json::Value>) -> Result<Vec<&'static Spec>, String> {
    let preferred = crate::settings::strings(&settings["preferred_languages"]);
    let mut files = Vec::<&Spec>::new();
    for key in ["dictation_language", "speech_language"] {
        for model in required(settings[key].as_str(), &preferred)? {
            if !files.iter().any(|s| s.id == model.id) {
                files.push(model);
            }
        }
    }
    Ok(files)
}

fn bytes(asset: &Spec) -> Result<Vec<u8>, String> {
    let file = catalog::ensure(asset, &|_, _| {})?;
    let mut buf = Vec::new();
    let input = std::fs::File::open(&file).map_err(|e| e.to_string())?;
    flate2::read::GzDecoder::new(input)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", asset.name))?;
    Ok(buf)
}

#[derive(Default)]
pub struct Engine {
    loaded: AtomicBool,
    // Limit idle weights even if the user switches through many languages.
    packs: Mutex<Vec<(String, Arc<tinyasr::Models>)>>,
    lid: Mutex<Option<tinyasr::lid::Model>>,
}

impl Engine {
    pub fn loaded(&self) -> bool {
        self.loaded.load(Ordering::Relaxed)
    }

    pub fn clear(&self) {
        self.loaded.store(false, Ordering::Relaxed);
        self.packs.lock().unwrap().clear();
        *self.lid.lock().unwrap() = None;
    }

    pub fn model(&self, locale: &str) -> Result<Arc<tinyasr::Models>, String> {
        let asset = pack(locale)?;
        let mut packs = self.packs.lock().unwrap();
        if let Some((_, m)) = packs.iter().find(|(id, _)| id == &asset.id) {
            return Ok(m.clone());
        }
        let mut model = tinyasr::Models::load(tinyasr::Files {
            asr: &bytes(asset)?,
            vad: &bytes(spec(VAD))?,
        })?;
        model.set_threads(crate::system::cores().min(4));
        let model = Arc::new(model);
        if packs.len() == 3 {
            packs.remove(0);
        }
        packs.push((asset.id.clone(), model.clone()));
        self.loaded.store(true, Ordering::Relaxed);
        Ok(model)
    }

    pub fn language(&self, pcm: &[f32], chosen: Option<&str>, preferred: &[String]) -> Result<String, String> {
        if let Some(locale) = languages::spoken(chosen, preferred) {
            return Ok(locale);
        }
        if preferred.is_empty() {
            return Err("Choose a speech language for Light.".into());
        }
        let mut lid = self.lid.lock().unwrap();
        if lid.is_none() {
            let mut model = tinyasr::lid::Model::from_bytes(&bytes(spec(LID))?)?;
            model.set_vad(&bytes(spec(VAD))?)?;
            model.set_threads(crate::system::cores().min(4));
            *lid = Some(model);
            self.loaded.store(true, Ordering::Relaxed);
        }
        let candidates: Vec<_> = preferred.iter().map(|l| code(l)).collect();
        let guess = lid.as_ref().unwrap().detect(pcm, &candidates);
        Ok(guess
            .and_then(|(lang, _)| preferred.iter().find(|l| code(l) == lang))
            .unwrap_or(&preferred[0])
            .clone())
    }

    pub fn transcribe(
        &self,
        pcm: &[f32],
        own: Range<usize>,
        start: i64,
        chosen: Option<&str>,
        preferred: &[String],
        vocabulary: &[String],
    ) -> Result<Vec<Sentence>, String> {
        let lang = self.language(pcm, chosen, preferred)?;
        let model = self.model(&lang)?;
        let phrases: Vec<_> = vocabulary.iter().map(String::as_str).collect();
        // Keep context across forced cuts but only emit words centred in this stretch.
        let decode = |beam, pad| -> Result<Vec<Sentence>, String> {
            let mut t = tinyasr::Transcription::new(&model, variant(&lang), beam)?;
            t.set_context_phrases(&phrases, 0.);
            if pad {
                t.push(&[0.; 4800]);
            }
            t.push(pcm);
            if pad {
                t.push(&[0.; 8000]);
            }
            t.finish();
            let shift = own.start as i64 + if pad { 4800 } else { 0 };
            let len = own.len() as i64;
            let mut out = Vec::new();
            for piece in t {
                let mut text = String::new();
                let mut times = Vec::new();
                for w in piece {
                    let a = (w.start * SAMPLE_RATE as f32) as i64 - shift;
                    let b = (w.end * SAMPLE_RATE as f32) as i64 - shift;
                    let mid = (a + b) / 2;
                    if (own.start > 0 && mid < 0) || (own.end < pcm.len() && mid >= len) {
                        continue;
                    }
                    append(&mut text, &w);
                    times.push((w.text, a.clamp(0, len), b.clamp(0, len)));
                }
                out.extend(segmenter::sentences(&text, &times, start, start + len, Some(&lang)));
            }
            Ok(out)
        };
        let mut found = decode(tinyasr::DEFAULT_BEAM, false)?;
        // Very short utterances can go blank. Retry locally without another download.
        if found.is_empty() {
            found = decode(1, false)?;
            if found.is_empty() {
                found = decode(tinyasr::DEFAULT_BEAM, true)?;
            }
        }
        Ok(found)
    }
}

fn append(text: &mut String, word: &tinyasr::Word) {
    if !word.join && !text.is_empty() {
        text.push(' ');
    }
    text.push_str(&word.text);
}

pub struct Preview<'a> {
    session: tinyasr::Session<'a>,
    committed: String,
}

impl<'a> Preview<'a> {
    pub fn new(model: &'a tinyasr::Models, lang: &str, vocab: &[String]) -> Result<Self, String> {
        let mut session = tinyasr::Session::new(
            model,
            variant(lang),
            tinyasr::Options {
                low_cpu: true,
                ..Default::default()
            },
        )?;
        session.set_context_phrases(&vocab.iter().map(String::as_str).collect::<Vec<_>>(), 0.);
        Ok(Self {
            session,
            committed: String::new(),
        })
    }

    pub fn feed(&mut self, pcm: &[f32]) -> Option<String> {
        let mut text = None;
        for event in self.session.push(pcm) {
            match event {
                tinyasr::Event::Commit(ws) => {
                    for w in ws {
                        append(&mut self.committed, &w);
                    }
                    text = Some(self.committed.clone());
                }
                tinyasr::Event::Partial { open, tail } => {
                    let mut line = self.committed.clone();
                    for w in open.iter().chain(&tail) {
                        append(&mut line, w);
                    }
                    text = Some(line);
                }
                _ => {}
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_subtle_speech_locale_has_a_pack() {
        for (locale, _) in languages::SPEECH {
            let model = pack(locale).unwrap();
            assert!(model.id.ends_with(".tzf"));
            assert!(model.size > 30_000_000 && model.size < 40_000_000);
            assert_eq!(model.sha256.len(), 64);
        }
        assert_eq!(code("nb-NO"), "no");
        assert_eq!(pack("en-GB").unwrap().id, EN);
        assert_eq!(pack("ru-RU").unwrap().id, "en-ru-uk.tzf");
        assert!(pack("unknown").is_err());
    }

    #[test]
    fn the_recognizer_gets_a_region_only_where_it_knows_one() {
        let told = ["en-GB", "en-US", "en-NZ", "en", "pt-BR", "nb-NO"].map(variant);
        assert_eq!(told, ["en-GB", "en-US", "en", "en", "pt", "no"]);
    }

    #[test]
    fn only_the_english_pack_is_downloaded_again() {
        for s in PACKS.iter() {
            let rev = if s.id == EN { "17d480f8" } else { "39021c53" };
            assert_eq!(s.file, format!("tiny-{rev}-{}.gz", s.id));
            assert!(s.url().contains(&format!("/{rev}")));
        }
    }

    #[test]
    fn auto_only_downloads_selected_packs_once() {
        let locales = ["en-GB", "en-US", "ru-RU", "uk-UA", "pl-PL"].map(String::from);
        assert!(required(None, &[]).is_err());
        assert_eq!(required(None, &locales[..2]).unwrap().len(), 2);
        assert_eq!(required(None, &locales[..4]).unwrap().len(), 4);
        let files = required(None, &locales).unwrap();
        assert_eq!(files.iter().map(|s| s.size).sum::<u64>(), 106_400_057);
        assert!(files.iter().all(|s| s.role == "light"));
    }

    #[test]
    fn explicit_choices_ignore_output_languages_and_unused_preferences() {
        let mut settings = crate::settings::DEFAULTS.clone();
        settings.insert("dictation_language".into(), json!("ru-RU"));
        settings.insert("speech_language".into(), json!("en-GB"));
        settings.insert("preferred_languages".into(), json!(["ja-JP", "de-DE"]));
        settings.insert("target_language".into(), json!("pl"));
        assert_eq!(plan(&settings).unwrap().iter().map(|s| s.size).sum::<u64>(), 70_708_255);
        settings.insert("speech_language".into(), json!("pl-PL"));
        assert_eq!(plan(&settings).unwrap().len(), 3);
    }

    #[test]
    fn joined_units_have_no_extra_space() {
        let mut text = String::new();
        for (part, join) in [("你", false), ("好", true), ("world", false)] {
            append(
                &mut text,
                &tinyasr::Word {
                    text: part.into(),
                    start: 0.,
                    end: 0.,
                    join,
                },
            );
        }
        assert_eq!(text, "你好 world");
    }
}
