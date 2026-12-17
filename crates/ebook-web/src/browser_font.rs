//! 浏览器端字体度量：把 Canvas2D `measureText` 包成 `ebook_layout::TextMeasurer`。
//!
//! 只在 wasm 上真正调用 JS；native 测试仍然走 `ebook-font` 的 `FontBook`。

use std::sync::{Mutex, OnceLock};

#[derive(Clone)]
struct FontMeta {
    family: String,
    weight: u16,
    style: u8,
}

fn font_table() -> &'static Mutex<Vec<FontMeta>> {
    static TABLE: OnceLock<Mutex<Vec<FontMeta>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn install_measurer(engine: &mut ebook_reader::Engine) {
    #[cfg(target_arch = "wasm32")]
    {
        font_table().lock().unwrap().clear();
        // 原生 Rust/Node contract 测试里没有 browserFont 全局，保持旧度量路径；
        // 浏览器 worker 会先 installBrowserFont() 再打开书。
        let global = js_sys::global();
        let has_browser_font = js_sys::Reflect::get(&global, &"browserFont".into())
            .map(|value| !value.is_undefined() && !value.is_null())
            .unwrap_or(false);
        if has_browser_font {
            engine.set_measurer(Some(Box::new(BrowserMeasurer::new())));
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = engine;
    }
}

pub fn fonts_json() -> String {
    let table = font_table().lock().unwrap();
    let values: Vec<serde_json::Value> = table
        .iter()
        .map(|font| {
            serde_json::json!({
                "family": font.family,
                "weight": font.weight,
                "style": font.style,
            })
        })
        .collect();
    serde_json::to_string(&values).unwrap_or_else(|_| String::from("[]"))
}

#[cfg(target_arch = "wasm32")]
mod wasm_impl {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    use ebook_ir::{FontId, FontSpec, FontStyle};
    use ebook_layout::{ShapeGlyph, TextMeasurer};
    use js_sys::Float32Array;
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = browserFont, js_name = shape)]
        fn js_shape(text: &str, family: &str, weight: u32, style: u32, size: f32) -> Float32Array;

        #[wasm_bindgen(js_namespace = browserFont, js_name = advance)]
        fn js_advance(ch: &str, family: &str, weight: u32, style: u32, size: f32) -> f32;

        #[wasm_bindgen(js_namespace = browserFont, js_name = metrics)]
        fn js_metrics(family: &str, weight: u32, style: u32, size: f32) -> Float32Array;

        #[wasm_bindgen(js_namespace = browserFont, js_name = covers)]
        fn js_covers(ch: &str, family: &str, weight: u32, style: u32, size: f32) -> bool;
    }

    #[derive(Clone)]
    struct BrowserFont {
        families: Vec<String>,
        family: String,
        weight: u16,
        style: u8,
    }

    pub struct BrowserMeasurer {
        fonts: RefCell<Vec<BrowserFont>>,
        metrics_cache: RefCell<HashMap<u32, (f32, f32)>>,
        advance_cache: RefCell<HashMap<(u32, u32), f32>>,
        covers_cache: RefCell<HashMap<(u16, u32), bool>>,
    }

    // wasm 单线程，引擎也只在同一个 worker 里使用这些 RefCell。
    unsafe impl Send for BrowserMeasurer {}

    fn style_code(style: FontStyle) -> u8 {
        match style {
            FontStyle::Normal => 0,
            FontStyle::Italic => 1,
            FontStyle::Oblique => 2,
        }
    }

    fn generic_keyword(name: &str) -> bool {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "serif"
                | "sans-serif"
                | "monospace"
                | "cursive"
                | "fantasy"
                | "system-ui"
                | "ui-serif"
                | "ui-sans-serif"
                | "ui-monospace"
                | "ui-rounded"
                | "emoji"
                | "math"
                | "fangsong"
        )
    }

    fn quote_family(name: &str) -> String {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if generic_keyword(trimmed) || (trimmed.starts_with('\'') && trimmed.ends_with('\'')) {
            return trimmed.to_string();
        }
        let mut out = String::with_capacity(trimmed.len() + 2);
        out.push('\'');
        for ch in trimmed.chars() {
            if ch == '\'' || ch == '\\' {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('\'');
        out
    }

    impl BrowserMeasurer {
        pub fn new() -> Self {
            Self {
                fonts: RefCell::new(Vec::new()),
                metrics_cache: RefCell::new(HashMap::new()),
                advance_cache: RefCell::new(HashMap::new()),
                covers_cache: RefCell::new(HashMap::new()),
            }
        }

        fn font(&self, id: FontId) -> BrowserFont {
            self.fonts
                .borrow()
                .get(id.0 as usize)
                .cloned()
                .unwrap_or_else(|| BrowserFont {
                    families: Vec::new(),
                    family: "serif".to_string(),
                    weight: 400,
                    style: 0,
                })
        }

        fn metrics_for(&self, font: FontId, size: f32) -> (f32, f32) {
            let key = (font.0 as u32) << 16 ^ size.to_bits();
            if let Some(value) = self.metrics_cache.borrow().get(&key) {
                return *value;
            }
            let f = self.font(font);
            let raw = js_metrics(&f.family, f.weight as u32, f.style as u32, size);
            let mut value = (size * 0.8, size * 0.2);
            if raw.length() >= 2 {
                let vals = raw.to_vec();
                if vals[0].is_finite() && vals[0] > 0.0 {
                    value = (vals[0], vals[1].max(0.0));
                }
            }
            self.metrics_cache.borrow_mut().insert(key, value);
            value
        }
    }

    impl TextMeasurer for BrowserMeasurer {
        fn advance(&self, ch: char, font: FontId, size: f32) -> f32 {
            let key = ((font.0 as u32) << 16) ^ size.to_bits();
            let cache_key = (key, ch as u32);
            if let Some(value) = self.advance_cache.borrow().get(&cache_key) {
                return *value;
            }
            let f = self.font(font);
            let mut buf = [0u8; 4];
            let text = ch.encode_utf8(&mut buf);
            let value = js_advance(text, &f.family, f.weight as u32, f.style as u32, size);
            let value = if value.is_finite() && value >= 0.0 {
                value
            } else {
                0.0
            };
            self.advance_cache.borrow_mut().insert(cache_key, value);
            value
        }

        fn ascent(&self, font: FontId, size: f32) -> f32 {
            self.metrics_for(font, size).0
        }

        fn descent(&self, font: FontId, size: f32) -> f32 {
            self.metrics_for(font, size).1
        }

        fn shape(&self, text: &str, font: FontId, size: f32, out: &mut Vec<ShapeGlyph>) -> f32 {
            if text.is_empty() || !size.is_finite() || size <= 0.0 {
                return 0.0;
            }
            let f = self.font(font);
            let widths = js_shape(text, &f.family, f.weight as u32, f.style as u32, size);
            let vec = widths.to_vec();
            let mut total = 0.0f32;
            let mut index = 0usize;
            for (offset, _) in text.char_indices() {
                let dx = vec
                    .get(index)
                    .copied()
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(0.0);
                total += dx;
                out.push(ShapeGlyph {
                    gid: index.min(u16::MAX as usize) as u16,
                    dx,
                    dy: 0.0,
                    ch: offset as u32,
                });
                index += 1;
            }
            total
        }

        fn covers(&self, ch: char, font: FontId) -> bool {
            let cache_key = (font.0, ch as u32);
            if let Some(value) = self.covers_cache.borrow().get(&cache_key) {
                return *value;
            }
            let f = self.font(font);
            let mut buf = [0u8; 4];
            let text = ch.encode_utf8(&mut buf);
            let value = js_covers(text, &f.family, f.weight as u32, f.style as u32, 16.0);
            self.covers_cache.borrow_mut().insert(cache_key, value);
            value
        }

        fn select(&self, spec: &FontSpec) -> FontId {
            let style = style_code(spec.style);
            let families: Vec<&str> = spec
                .families
                .iter()
                .map(|family| family.as_str())
                .filter(|name| !name.trim().is_empty())
                .collect();
            {
                let fonts = self.fonts.borrow();
                for (index, font) in fonts.iter().enumerate() {
                    if font.weight == spec.weight
                        && font.style == style
                        && font.families.len() == families.len()
                        && font
                            .families
                            .iter()
                            .zip(families.iter())
                            .all(|(stored, next)| stored == next)
                    {
                        return FontId(index as u16);
                    }
                }
            }
            let mut css_families: Vec<String> = families
                .iter()
                .map(|name| quote_family(name))
                .filter(|name| !name.is_empty())
                .collect();
            if css_families.is_empty() {
                css_families.push("serif".to_string());
            }
            let family = css_families.join(", ");
            let mut fonts = self.fonts.borrow_mut();
            let id = FontId(fonts.len() as u16);
            fonts.push(BrowserFont {
                families: families.iter().map(|name| (*name).to_string()).collect(),
                family: family.clone(),
                weight: spec.weight,
                style,
            });
            font_table().lock().unwrap().push(FontMeta {
                family,
                weight: spec.weight,
                style,
            });
            id
        }

        fn select_char(&self, spec: &FontSpec, _ch: char) -> FontId {
            self.select(spec)
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm_impl::BrowserMeasurer;
