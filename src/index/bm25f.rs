//! BM25F: раздельный учёт названий, артикулов, описаний и категорий.

/// Число текстовых полей в канонической модели документа.
pub const FIELD_COUNT: usize = 4;

/// Параметры BM25F. Фиксированы в формате индекса; калибровка — блок 4.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bm25fParams {
    pub k1: f64,
    pub b: [f64; FIELD_COUNT],
    pub weights: [f64; FIELD_COUNT],
}

impl Default for Bm25fParams {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: [0.75; FIELD_COUNT],
            weights: [0.50, 0.20, 0.20, 0.10],
        }
    }
}

/// Нормированная частота термина по полям.
pub fn normalized_tf(
    field_tf: [u32; FIELD_COUNT],
    field_len: [u32; FIELD_COUNT],
    avg_field_len: [f64; FIELD_COUNT],
    params: &Bm25fParams,
) -> f64 {
    let mut combined = 0.0f64;
    for field in 0..FIELD_COUNT {
        let denominator = 1.0 - params.b[field]
            + params.b[field] * field_len[field] as f64 / avg_field_len[field].max(1e-9);
        combined += params.weights[field] * field_tf[field] as f64 / denominator;
    }
    combined
}

/// Вклад одного термина в оценку документа.
pub fn contribution(normalized: f64, idf: f64, params: &Bm25fParams) -> f32 {
    (idf * normalized / (params.k1 + normalized)) as f32
}

/// IDF по коллекции; совпадает с формулой блока 1.
pub fn idf(document_count: usize, document_frequency: usize) -> f64 {
    let n = document_count as f64;
    let df = document_frequency as f64;
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}
