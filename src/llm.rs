//! Local text generation via an embedded llama.cpp. The model is loaded on
//! first use and dropped again after a period of inactivity to free RAM.

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::logit_bias::LlamaLogitBias;
use llama_cpp_2::token::LlamaToken;
use llama_cpp_2::{LlamaBackendDeviceType, list_llama_ggml_backend_devices};
use std::num::NonZeroU32;
use std::path::PathBuf;

/// Upper bound on context; the actual context is sized per request so a short
/// sentence doesn't reserve hundreds of MB of KV cache.
const MAX_CTX: usize = 4096;
const N_BATCH: usize = 512;
pub const DECODE_FAILED: &str = "The local model couldn't finish generating. Try again.";

pub struct Llm {
    backend: LlamaBackend,
    model: Option<LlamaModel>,
    path: PathBuf,
    threads: i32,
    gpu_layers: u32,
}

impl Llm {
    pub fn new(path: PathBuf, threads: i32) -> Result<Self, String> {
        let mut backend = LlamaBackend::init().map_err(|e| e.to_string())?;
        if std::env::var_os("NIBRIFT_DEBUG").is_none() {
            backend.void_logs();
        }
        // Only offload to GPU automatically when a discrete GPU/accelerator is present
        // (integrated UMA GPUs like Intel HD Graphics share system RAM and are slower than CPU).
        let gpu_layers = std::env::var("NIBRIFT_GPU_LAYERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| if has_discrete_gpu() { 99 } else { 0 });
        Ok(Self { backend, model: None, path, threads, gpu_layers })
    }

    pub fn model_exists(&self) -> bool {
        self.path.is_file()
    }

    /// Switches to a different local GGUF model file, unloading the previous one.
    pub fn set_path(&mut self, path: PathBuf) {
        if self.path != path {
            self.model = None;
            self.path = path;
        }
    }

    /// Loads the model if it isn't in memory yet.
    pub fn load(&mut self) -> Result<(), String> {
        self.model().map(|_| ())
    }

    pub fn unload(&mut self) {
        self.model = None;
    }

    fn model(&mut self) -> Result<&LlamaModel, String> {
        if self.model.is_none() {
            if !self.model_exists() {
                return Err("model-missing".into());
            }
            // Read the weights straight into llama.cpp's (repacked) buffers instead
            // of mmapping: otherwise a second, file-backed copy lingers in RSS.
            let params = LlamaModelParams::default()
                .with_use_mmap(false)
                .with_n_gpu_layers(self.gpu_layers);
            let m = LlamaModel::load_from_file(&self.backend, &self.path, &params)
                .map_err(|e| format!("Could not load model: {e}"))?;
            self.model = Some(m);
        }
        Ok(self.model.as_ref().unwrap())
    }

    /// Reads `system` and `user` into a fresh context, ready to be answered up
    /// to `max_tokens` long. Reading the prompt is the slow part on a CPU, so
    /// one `Prompt` serves every option written for the same text.
    pub fn prompt(
        &self, system: &str, user: &str, max_tokens: usize, is_current: impl Fn() -> bool,
    ) -> Result<Prompt<'_>, String> {
        let threads = self.threads;
        let model = self.model.as_ref().ok_or("model-missing")?;

        let mut prompt = format_prompt(model, system, user)?;
        // Qwen3 models are hybrid reasoners; an empty think block is how their own
        // template disables thinking. Other ChatML models would echo it as text.
        if model.meta_val_str("general.architecture").is_ok_and(|a| a.starts_with("qwen3")) {
            prompt.push_str("<think>\n\n</think>\n\n");
        }

        let tokens = model.vocab().tokenize(prompt.as_bytes(), true, true);
        let budget = MAX_CTX.saturating_sub(tokens.len());
        if budget < 16 || tokens.is_empty() {
            return Err("That selection is too long for the local model.".into());
        }
        let max_tokens = max_tokens.min(budget);
        let n_ctx = (tokens.len() + max_tokens).div_ceil(256) * 256;

        let offload = self.gpu_layers > 0;
        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(n_ctx.min(MAX_CTX) as u32))
            .with_n_batch(N_BATCH as u32)
            .with_n_threads(threads)
            .with_n_threads_batch(threads)
            .with_offload_kqv(offload)
            .with_op_offload(offload);
        let ctx = model.new_context(&self.backend, ctx_params).map_err(|e| e.to_string())?;
        let mut prompt = Prompt {
            model, ctx, batch: LlamaBatch::new(N_BATCH, 1), tokens, max_tokens, used: false,
        };
        prompt.read_from(0, is_current)?;
        Ok(prompt)
    }
}

/// A prompt the model has already read; see `Llm::prompt`.
pub struct Prompt<'a> {
    model: &'a LlamaModel,
    ctx: LlamaContext<'a>,
    batch: LlamaBatch<'a>,
    tokens: Vec<LlamaToken>,
    max_tokens: usize,
    /// An earlier answer is still in the context and has to be dropped first.
    used: bool,
}

impl Prompt<'_> {
    fn read_from(&mut self, start: usize, is_current: impl Fn() -> bool) -> Result<(), String> {
        let last = self.tokens.len() - 1;
        let batch_size = (self.ctx.n_batch() as usize).min(N_BATCH);
        for (i, chunk) in self.tokens[start..].chunks(batch_size).enumerate() {
            if !is_current() {
                return Err("Generation cancelled".into());
            }
            self.batch.clear();
            for (j, &token) in chunk.iter().enumerate() {
                let pos = start + i * batch_size + j;
                self.batch.add(token, pos as i32, &[0], pos == last).map_err(|e| e.to_string())?;
            }
            decode(&mut self.ctx, &mut self.batch)?;
        }
        Ok(())
    }

    /// Writes one answer at sampling temperature `temp`. The reply may not open
    /// with the first word of any text in `avoid`, which is how several different
    /// rewrites of one sentence are obtained from a model that tends to repeat
    /// itself. `on_text` receives the full text generated so far
    /// after each token. Returning `false` from it stops generation early.
    pub fn generate(
        &mut self,
        temp: f32,
        avoid: &[&str],
        is_current: impl Fn() -> bool,
        mut on_text: impl FnMut(&str) -> bool,
    ) -> Result<String, String> {
        if self.used {
            // Recurrent and hybrid models can reject partial cache removal.
            // If rewind fails, decode the full prompt into a cleared context.
            let last = self.tokens.len() - 1;
            let rewound = self.ctx
                .clear_kv_cache_seq(Some(0), Some(last as u32), None)
                .unwrap_or(false);
            if !rewound || self.read_from(last, &is_current).is_err() {
                self.ctx.clear_kv_cache();
                self.read_from(0, &is_current)?;
            }
        }
        self.used = true;
        let model = self.model;
        let vocab = model.vocab();
        let (ctx, batch) = (&mut self.ctx, &mut self.batch);
        let max_tokens = self.max_tokens.min((ctx.n_ctx() as usize).saturating_sub(self.tokens.len()));

        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let chain = |first: Option<LlamaSampler>| {
            LlamaSampler::chain_simple(first.into_iter().chain([
                LlamaSampler::penalties(model.n_vocab(), 64, 1.05, 0.0, 0.0),
                LlamaSampler::top_k(40),
                LlamaSampler::top_p(0.9, 1),
                LlamaSampler::min_p(0.05, 1),
                LlamaSampler::temp(temp),
                LlamaSampler::dist(seed),
            ]))
        };
        let mut sampler = chain(None);
        // Only the first token is restricted: the opening words `avoid` starts
        // with, with and without a leading space.
        let banned: Vec<LlamaLogitBias> = avoid
            .iter()
            .flat_map(|text| {
                let text = text.trim();
                [text.to_string(), format!(" {text}")]
            })
            .filter_map(|text| vocab.tokenize(text.as_bytes(), false, false).first().copied())
            .map(|token| LlamaLogitBias::new(token, f32::NEG_INFINITY))
            .collect();
        let mut opening = (!banned.is_empty()).then(|| chain(Some(LlamaSampler::logit_bias(model.n_vocab(), &banned))));

        let mut out = Vec::with_capacity(max_tokens * 4);
        let mut pos = self.tokens.len() as i32;
        for step in 0..max_tokens {
            if !is_current() {
                break;
            }
            let tok = match opening.take() {
                Some(mut first) => first.sample(ctx, batch.n_tokens() - 1),
                None => sampler.sample(ctx, batch.n_tokens() - 1),
            };
            if vocab.is_eog(tok) {
                break;
            }
            vocab.token_to_piece_into(tok, &mut out, false, None);
            let valid = match std::str::from_utf8(&out) {
                Ok(s) => s,
                Err(e) => std::str::from_utf8(&out[..e.valid_up_to()]).unwrap(),
            };
            // No further logits are needed once the answer hits its token cap.
            if !on_text(valid) || step + 1 == max_tokens {
                break;
            }
            batch.clear();
            batch.add(tok, pos, &[0], true).map_err(|e| e.to_string())?;
            pos += 1;
            decode(ctx, batch)?;
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

fn decode(ctx: &mut LlamaContext<'_>, batch: &mut LlamaBatch<'_>) -> Result<(), String> {
    ctx.decode(batch).map_err(|err| {
        eprintln!("nibrift: local model decode failed ({} tokens): {err}", batch.n_tokens());
        DECODE_FAILED.into()
    })
}

/// Checks that `path` is a readable GGUF model file.
pub fn is_gguf(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|()| &magic == b"GGUF")
}

/// Formats `system` and `user` using the model's embedded chat template,
/// falling back to a user-only message (for templates without a system role)
/// or a plain prompt if the GGUF has no chat template metadata.
fn format_prompt(model: &LlamaModel, system: &str, user: &str) -> Result<String, String> {
    if let Ok(tmpl) = model.chat_template(None) {
        let msgs = [
            LlamaChatMessage::new("system".into(), system.into()).map_err(|e| e.to_string())?,
            LlamaChatMessage::new("user".into(), user.into()).map_err(|e| e.to_string())?,
        ];
        if let Ok(prompt) = model.apply_chat_template(&tmpl, &msgs, true) {
            return Ok(prompt);
        }
        let combined = [LlamaChatMessage::new("user".into(), format!("{system}\n\n{user}"))
            .map_err(|e| e.to_string())?];
        if let Ok(prompt) = model.apply_chat_template(&tmpl, &combined, true) {
            return Ok(prompt);
        }
    }
    Ok(format!("System: {system}\n\nUser: {user}\n\nAssistant:\n"))
}

fn has_discrete_gpu() -> bool {
    list_llama_ggml_backend_devices()
        .into_iter()
        .any(|d| matches!(d.device_type, LlamaBackendDeviceType::Gpu | LlamaBackendDeviceType::Accelerator))
}
