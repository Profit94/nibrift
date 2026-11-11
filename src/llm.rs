//! Local text generation via an embedded llama.cpp. The model is loaded on
//! first use and dropped again after a period of inactivity to free RAM.

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::logit_bias::LlamaLogitBias;
use std::num::NonZeroU32;
use std::path::PathBuf;

/// Upper bound on context; the actual context is sized per request so a short
/// sentence doesn't reserve hundreds of MB of KV cache.
const MAX_CTX: usize = 4096;
const N_BATCH: usize = 512;

pub struct Llm {
    backend: LlamaBackend,
    model: Option<LlamaModel>,
    path: PathBuf,
    threads: i32,
}

impl Llm {
    pub fn new(path: PathBuf, threads: i32) -> Result<Self, String> {
        let mut backend = LlamaBackend::init().map_err(|e| e.to_string())?;
        if std::env::var_os("NIBRIFT_DEBUG").is_none() {
            backend.void_logs();
        }
        Ok(Self { backend, model: None, path, threads })
    }

    pub fn model_exists(&self) -> bool {
        self.path.is_file()
    }

    /// Loads the model now if it exists; failures surface on the real request.
    pub fn warm(&mut self) {
        let _ = self.model();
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
            let params = LlamaModelParams::default().with_use_mmap(false);
            let m = LlamaModel::load_from_file(&self.backend, &self.path, &params)
                .map_err(|e| format!("Could not load model: {e}"))?;
            self.model = Some(m);
        }
        Ok(self.model.as_ref().unwrap())
    }

    /// Runs one chat turn at sampling temperature `temp`. The reply may not open
    /// with the first word of any text in `avoid`, which is how several different
    /// rewrites of one sentence are obtained from a model that tends to repeat
    /// itself. `on_text` receives the full text generated so far
    /// after each token. Returning `false` from it stops generation early.
    pub fn generate(
        &mut self,
        system: &str,
        user: &str,
        max_tokens: usize,
        temp: f32,
        avoid: &[&str],
        mut on_text: impl FnMut(&str) -> bool,
    ) -> Result<String, String> {
        let threads = self.threads;
        self.model()?;
        let model = self.model.as_ref().unwrap();
        let backend = &self.backend;

        let msgs = [
            LlamaChatMessage::new("system".into(), system.into()).map_err(|e| e.to_string())?,
            LlamaChatMessage::new("user".into(), user.into()).map_err(|e| e.to_string())?,
        ];
        let tmpl = model.chat_template(None).map_err(|e| e.to_string())?;
        let mut prompt = model.apply_chat_template(&tmpl, &msgs, true).map_err(|e| e.to_string())?;
        // Qwen3 models are hybrid reasoners; an empty think block is how their own
        // template disables thinking. Other ChatML models would echo it as text.
        if model.meta_val_str("general.architecture").is_ok_and(|a| a.starts_with("qwen3")) {
            prompt.push_str("<think>\n\n</think>\n\n");
        }

        let vocab = model.vocab();
        let tokens = vocab.tokenize(prompt.as_bytes(), true, true);
        let budget = MAX_CTX.saturating_sub(tokens.len());
        if budget < 16 {
            return Err("That selection is too long for the local model.".into());
        }
        let max_tokens = max_tokens.min(budget);
        let n_ctx = (tokens.len() + max_tokens).div_ceil(256) * 256;

        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(n_ctx.min(MAX_CTX) as u32))
            .with_n_batch(N_BATCH as u32)
            .with_n_threads(threads)
            .with_n_threads_batch(threads);
        let mut ctx = model.new_context(backend, ctx_params).map_err(|e| e.to_string())?;

        let mut batch = LlamaBatch::new(N_BATCH, 1);
        let last = tokens.len() - 1;
        for (ci, chunk) in tokens.chunks(N_BATCH).enumerate() {
            batch.clear();
            for (j, &t) in chunk.iter().enumerate() {
                let pos = ci * N_BATCH + j;
                batch.add(t, pos as i32, &[0], pos == last).map_err(|e| e.to_string())?;
            }
            ctx.decode(&mut batch).map_err(|e| e.to_string())?;
        }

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

        let mut out: Vec<u8> = Vec::new();
        let mut pos = tokens.len() as i32;
        for _ in 0..max_tokens {
            let tok = match opening.take() {
                Some(mut first) => first.sample(&ctx, batch.n_tokens() - 1),
                None => sampler.sample(&ctx, batch.n_tokens() - 1),
            };
            if vocab.is_eog(tok) {
                break;
            }
            out.extend(vocab.token_to_piece(tok, false, None));
            let valid = match std::str::from_utf8(&out) {
                Ok(s) => s,
                Err(e) => std::str::from_utf8(&out[..e.valid_up_to()]).unwrap(),
            };
            if !on_text(valid) {
                break;
            }
            batch.clear();
            batch.add(tok, pos, &[0], true).map_err(|e| e.to_string())?;
            pos += 1;
            ctx.decode(&mut batch).map_err(|e| e.to_string())?;
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}
