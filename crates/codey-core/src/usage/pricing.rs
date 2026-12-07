//! Per-model API list pricing and token cost breakdown.

use super::*;

// ---- Model Pricing ----------------------------------------------------------

/// Per-million-token API list prices in USD.
#[derive(Clone, Copy, Debug)]
pub struct ModelPricing {
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CostBreakdown {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
    /// Estimated USD saved vs paying full input price for cached reads.
    pub cache_savings: f64,
}

impl CostBreakdown {
    pub fn total(&self) -> f64 {
        self.input + self.cache_read + self.cache_write + self.output
    }

    pub fn add(&mut self, other: CostBreakdown) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.cache_savings += other.cache_savings;
    }
}

/// Look up list API pricing (USD per 1M tokens) for a model name.
/// Returns `None` for unpriced / internal models so the UI labels them `Unpriced`.
pub fn model_pricing(model: &str) -> Option<ModelPricing> {
    let raw = model.trim().to_ascii_lowercase();
    if raw.is_empty() || raw == "unknown" {
        return None;
    }
    // Strip provider prefixes like `anthropic/`, `openai/`, `google/`, `models/`.
    let m = raw
        .rsplit('/')
        .next()
        .unwrap_or(&raw)
        .trim_start_matches("models/");

    // Internal / opaque Antigravity / preview identifiers with no public list price.
    if m.starts_with("antigravity-model-") {
        return None;
    }

    let p = |input: f64, cache_read: f64, cache_write: f64, output: f64| ModelPricing {
        input_per_m: input,
        cache_read_per_m: cache_read,
        cache_write_per_m: cache_write,
        output_per_m: output,
    };

    // Anthropic Claude models
    if m.contains("claude") {
        if m.contains("opus-4-6") || m.contains("opus-4.6") || m.contains("opus-4-5") || m.contains("opus-4.5") {
            return Some(p(5.0, 0.50, 6.25, 25.0));
        }
        if m.contains("opus") {
            return Some(p(15.0, 1.50, 18.75, 75.0));
        }
        if m.contains("haiku-4-5") || m.contains("haiku-4.5") {
            return Some(p(1.0, 0.10, 1.25, 5.0));
        }
        if m.contains("haiku") {
            return Some(p(0.80, 0.08, 1.0, 4.0));
        }
        // Sonnet 3.5 / 3.7 / 4 / 4.5 / 4.6
        return Some(p(3.0, 0.30, 3.75, 15.0));
    }

    // OpenAI / Codex models
    if m.starts_with("gpt-6") {
        if m.contains("mini") || m.contains("nano") {
            return Some(p(0.50, 0.05, 0.50, 3.0));
        }
        return Some(p(3.0, 0.30, 3.0, 18.0));
    }
    if m.starts_with("gpt-5.4") || m.starts_with("gpt-5-4") {
        if m.contains("mini") {
            return Some(p(0.75, 0.075, 0.75, 4.50));
        }
        if m.contains("nano") {
            return Some(p(0.20, 0.02, 0.20, 1.25));
        }
        if m.contains("pro") {
            return Some(p(30.0, 3.0, 30.0, 180.0));
        }
        return Some(p(2.50, 0.25, 2.50, 15.0));
    }
    if m.starts_with("gpt-5.3") || m.starts_with("gpt-5.2") {
        if m.contains("spark") || m.contains("mini") {
            return Some(p(0.40, 0.04, 0.40, 2.0));
        }
        return Some(p(1.75, 0.175, 1.75, 14.0));
    }
    if m.starts_with("gpt-5.1") || m.starts_with("gpt-5") || m.contains("codex") {
        if m.contains("nano") {
            return Some(p(0.05, 0.005, 0.05, 0.40));
        }
        if m.contains("mini") {
            return Some(p(0.25, 0.025, 0.25, 2.0));
        }
        return Some(p(1.25, 0.125, 1.25, 10.0));
    }
    if m.starts_with("gpt-4.1") {
        if m.contains("nano") {
            return Some(p(0.10, 0.025, 0.10, 0.40));
        }
        if m.contains("mini") {
            return Some(p(0.40, 0.10, 0.40, 1.60));
        }
        return Some(p(2.0, 0.50, 2.0, 8.0));
    }
    if m.starts_with("gpt-4o") {
        if m.contains("mini") {
            return Some(p(0.15, 0.075, 0.15, 0.60));
        }
        return Some(p(2.50, 1.25, 2.50, 10.0));
    }
    if m.starts_with("o3") {
        if m.contains("mini") {
            return Some(p(1.10, 0.275, 1.10, 4.40));
        }
        return Some(p(2.0, 0.50, 2.0, 8.0));
    }
    if m.starts_with("o4-mini") {
        return Some(p(1.10, 0.275, 1.10, 4.40));
    }

    // Google Gemini / Antigravity Gemini models
    if m.contains("gemini") {
        if m.contains("flash-lite") {
            return Some(p(0.10, 0.01, 0.10, 0.40));
        }
        if m.contains("flash") {
            return Some(p(0.30, 0.03, 0.30, 2.50));
        }
        if m.contains("gemini-3") || m.contains("gemini-4") {
            return Some(p(2.0, 0.20, 2.0, 12.0));
        }
        // gemini-2.5-pro and similar
        return Some(p(1.25, 0.125, 1.25, 10.0));
    }

    // Kimi / Moonshot
    if m.contains("kimi") || m.contains("moonshot") {
        return Some(p(0.60, 0.15, 0.60, 2.50));
    }

    // DeepSeek
    if m.contains("deepseek") {
        if m.contains("r1") || m.contains("reasoner") {
            return Some(p(0.55, 0.14, 0.55, 2.19));
        }
        return Some(p(0.27, 0.07, 0.27, 1.10));
    }

    // xAI Grok
    if m.contains("grok") {
        if m.contains("mini") || m.contains("fast") {
            return Some(p(0.30, 0.075, 0.30, 0.50));
        }
        return Some(p(3.0, 0.75, 3.0, 15.0));
    }

    None
}

pub fn event_cost(ev: &UsageEvent) -> Option<CostBreakdown> {
    let price = model_pricing(&ev.model)?;
    let per_m = 1_000_000.0;
    let input = (ev.uncached_input as f64 / per_m) * price.input_per_m;
    let cache_read = (ev.cache_read as f64 / per_m) * price.cache_read_per_m;
    let cache_write = (ev.cache_write as f64 / per_m) * price.cache_write_per_m;
    let output = (ev.output as f64 / per_m) * price.output_per_m;
    let cache_savings =
        (ev.cache_read as f64 / per_m) * (price.input_per_m - price.cache_read_per_m).max(0.0);
    Some(CostBreakdown { input, cache_read, cache_write, output, cache_savings })
}

