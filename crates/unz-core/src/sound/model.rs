//! The two models, run with `tract` (pure Rust, nothing to install):
//!
//! - **Discogs-EffNet** (Essentia, MTG / Universitat Pompeu Fabra): hears a
//!   2-second patch and says how much it sounds like each of 400 Discogs
//!   styles, and gives 1280 numbers describing the sound (an "embedding":
//!   tracks that sound alike get similar numbers).
//! - **voice/instrumental**: a small model on those 1280 numbers.
//!
//! They are downloaded on first use to `data/models/` (about 18 MB). Their
//! licence is CC BY-NC-SA 4.0: free for personal, non-commercial use.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use sha2::{Digest as _, Sha256};
use tract_onnx::prelude::*;

use super::mel::{BANDS, PATCH};
use crate::config::Settings;

pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

pub const EFFNET: ModelFile = ModelFile {
    name: "discogs-effnet-bsdynamic-1.onnx",
    url: "https://essentia.upf.edu/models/feature-extractors/discogs-effnet/discogs-effnet-bsdynamic-1.onnx",
    sha256: "a280825b334797cf677939db8cd5762c0392aedd0ca6415dbc1cd083f045e43c",
};

pub const VOICE: ModelFile = ModelFile {
    name: "voice_instrumental-discogs-effnet-1.onnx",
    url: "https://essentia.upf.edu/models/classification-heads/voice_instrumental/voice_instrumental-discogs-effnet-1.onnx",
    sha256: "20155e4c439714b0c45c08644b73c8e12d9dccb173bd4ab9934bf1e5aee837ca",
};

pub const FILES: [&ModelFile; 2] = [&EFFNET, &VOICE];

/// Numbers in the embedding.
pub const EMBEDDING: usize = 1280;
/// Styles the model knows.
pub const STYLES: usize = 400;

pub fn dir(settings: &Settings) -> PathBuf {
    settings.data_dir().join("models")
}

/// Model files not downloaded yet.
pub fn missing(settings: &Settings) -> Vec<&'static ModelFile> {
    FILES
        .into_iter()
        .filter(|f| !dir(settings).join(f.name).is_file())
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads the missing models, checking each is the file it should be.
pub fn download(settings: &Settings) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();
    let dir = dir(settings);
    std::fs::create_dir_all(&dir)?;
    for file in missing(settings) {
        log::info!("downloading the sound model {}", file.name);
        let mut response = agent
            .get(file.url)
            .header("User-Agent", crate::tagging::online::USER_AGENT)
            .call()
            .with_context(|| format!("downloading {}", file.url))?;
        let mut bytes = Vec::new();
        response
            .body_mut()
            .with_config()
            .limit(64 << 20)
            .reader()
            .read_to_end(&mut bytes)?;
        let got = sha256(&bytes);
        if got != file.sha256 {
            bail!("{} isn't the expected file (sha256 {got})", file.name);
        }
        let part = dir.join(format!("{}.part", file.name));
        std::fs::File::create(&part)?.write_all(&bytes)?;
        std::fs::rename(&part, dir.join(file.name))?;
    }
    Ok(())
}

type Plan = Arc<TypedSimplePlan>;

fn load(path: &Path) -> Result<Plan> {
    let model = tract_onnx::onnx()
        .model_for_path(path)
        .with_context(|| format!("reading {}", path.display()))?
        .into_optimized()?
        .into_runnable()?;
    Ok(model)
}

/// Both models, ready to run.
pub struct Models {
    effnet: Plan,
    voice: Plan,
}

/// What the models heard in a whole track (averaged over its patches).
#[derive(Debug, Clone)]
pub struct Heard {
    /// How much each of the 400 styles fits, 0-1.
    pub styles: Vec<f32>,
    /// How likely there's singing or speech, 0-1.
    pub voice: f32,
    pub embedding: Vec<f32>,
}

/// Patches sent to the model at once.
const BATCH: usize = 16;

impl Models {
    pub fn load(dir: &Path) -> Result<Models> {
        Ok(Models {
            effnet: load(&dir.join(EFFNET.name))?,
            voice: load(&dir.join(VOICE.name))?,
        })
    }

    /// Runs the models over `n` patches (see `mel::patches`).
    pub fn hear(&self, patches: &[f32], n: usize) -> Result<Heard> {
        if n == 0 {
            bail!("too short to hear");
        }
        let size = PATCH * BANDS;
        let mut styles = vec![0f32; STYLES];
        let mut embeddings: Vec<f32> = Vec::with_capacity(n * EMBEDDING);
        for chunk in patches.chunks(size * BATCH) {
            let k = chunk.len() / size;
            let input: Tensor = tract_ndarray::Array3::from_shape_vec((k, PATCH, BANDS), chunk.to_vec())?.into();
            let out = self.effnet.run(tvec!(input.into()))?;
            for row in out[0]
                .to_plain_array_view::<f32>()?
                .as_slice()
                .context("styles")?
                .chunks(STYLES)
            {
                for (sum, v) in styles.iter_mut().zip(row) {
                    *sum += v;
                }
            }
            embeddings.extend_from_slice(out[1].to_plain_array_view::<f32>()?.as_slice().context("embedding")?);
        }
        styles.iter_mut().for_each(|s| *s /= n as f32);

        // voice: the small model on each patch's embedding, averaged
        let input: Tensor = tract_ndarray::Array2::from_shape_vec((n, EMBEDDING), embeddings.clone())?.into();
        let out = self.voice.run(tvec!(input.into()))?;
        let probabilities = out[0].to_plain_array_view::<f32>()?;
        let probabilities = probabilities.as_slice().context("voice")?;
        let voice = probabilities.chunks(2).map(|p| p[1]).sum::<f32>() / n as f32;

        let mut embedding = vec![0f32; EMBEDDING];
        for row in embeddings.chunks(EMBEDDING) {
            for (sum, v) in embedding.iter_mut().zip(row) {
                *sum += v;
            }
        }
        embedding.iter_mut().for_each(|e| *e /= n as f32);
        Ok(Heard {
            styles,
            voice,
            embedding,
        })
    }
}

/// The models, loaded once and shared (loading takes a moment).
pub fn shared(settings: &Settings) -> Result<Arc<Models>> {
    static LOADED: Mutex<Option<(PathBuf, Arc<Models>)>> = Mutex::new(None);
    let dir = dir(settings);
    let mut loaded = LOADED.lock().unwrap();
    if let Some((at, models)) = loaded.as_ref()
        && *at == dir
    {
        return Ok(models.clone());
    }
    if !missing(settings).is_empty() {
        // offline or the site is down: try again in a while, not every tick
        static FAILED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        let mut failed = FAILED.lock().unwrap();
        if failed.is_some_and(|at| at.elapsed() < Duration::from_secs(600)) {
            bail!("the sound model couldn't be downloaded; trying again later");
        }
        if let Err(e) = download(settings) {
            *failed = Some(std::time::Instant::now());
            return Err(e);
        }
    }
    let models = Arc::new(Models::load(&dir)?);
    *loaded = Some((dir, models.clone()));
    Ok(models)
}
