//! Instrumentación metadata-only del "hidden thinking" de Anthropic.
//!
//! Anthropic reporta razonamiento que retiene del cliente mediante
//! `content_block_delta` con `delta.type == "thinking_delta"`, `thinking`
//! vacío y un `estimated_tokens` positivo. El traductor ya convierte ese
//! evento en liveness (ver [`crate::sse::UpstreamSseChunk::is_liveness`]),
//! pero esa conversión es invisible: no queda rastro de que el modelo estuvo
//! razonando ni de cuánto estimó.
//!
//! # Forma de línea real
//!
//! Este módulo clasifica la línea SSE **cruda**, tal y como la entregan
//! `SseParser::next_line` + `decode_and_record_line`, es decir **una línea por
//! llamada**:
//!
//! ```text
//! event: content_block_delta
//! data: {"index":0,"delta":{...}}
//! ```
//!
//! La forma combinada `"content_block_delta\ndata: {...}"` la fabrica
//! `parse_anthropic_sse_stream_line` (sse/anthropic/parser.rs) **después** de
//! que este probe haya corrido: el probe se invoca antes del traductor a
//! propósito, para ver el evento que el traductor descarta. Por eso el evento
//! se trackea aquí con un flag propio en lugar de leer
//! `StreamingState::current_event_type`, que en ese punto todavía contiene el
//! evento anterior: depender de ese orden entre módulos sería frágil y
//! silenciosamente incorrecto. El flag es un `bool` y no el nombre del
//! evento: ese texto lo controla el upstream y no se conserva.
//!
//! `decode_and_record_line` filtra las líneas vacías y los comentarios antes
//! de que este probe las vea, así que el único `data:` que debe clasificarse
//! es el que sigue a su `event:`. Por eso el flag es de **un solo uso**: la
//! primera línea `data:` lo consume, igual que el traductor resuelve como
//! `unknown` (y descarta) un `data:` que llega después del delimitador en
//! blanco. Límite conocido: un evento con varias líneas `data:` (permitido
//! por SSE, que Anthropic no emite) se cuenta una sola vez; el probe nunca
//! sobrecuenta respecto al traductor.
//!
//! # Qué se registra
//!
//! * tipo de delta (`thinking_delta` / `text_delta`) y block index.
//! * `estimated_tokens` solo cuando es un entero positivo válido — mismo
//!   criterio exacto que el traductor (`Option<i64>` con `> 0` en
//!   `sse/anthropic/events.rs`), para que el contador no diverja de la
//!   clasificación real.
//! * longitudes en bytes de `thinking` / `text` — **nunca su contenido**.
//!
//! # Qué no se registra
//!
//! SSE crudo, JSON completo, texto, nombre de evento controlado por el
//! upstream, headers, auth, `stop_reason`, usage facturado ni request body.
//! `estimated_tokens` es una estimación del vendor, **no** uso facturado:
//! nada de aquí alimenta `StreamingState::usage`, `ttft_ms` ni el stop
//! reason, y ningún contador altera un deadline del stream.
//!
//! Tampoco se emite ningún `StageEvent`. `publish_stage_global`
//! (openproxy-analytics) aplica `stage_rank`, que devuelve 0 para un stage
//! desconocido: un `"reasoning_hidden"` **retrocedería** el stage del intento
//! de `streaming` (rank 3) a rank 0 en el `INFLIGHT_REGISTRY` compartido, o
//! insertaría un intento fantasma si la clave aún no existiera. La
//! observabilidad queda en `tracing`, que es metadata-only y no tiene
//! efectos sobre estado compartido.

use serde_json::Value;

/// Tope de línea inspeccionada. Se alinea con el límite que ya impone el
/// parser SSE ([`crate::sse::MAX_SSE_LINE_BYTES`]): una línea más grande
/// nunca llega a clasificarse en el pipeline, así que un tope menor aquí
/// solo produciría subconteos silenciosos.
pub(crate) const MAX_PROBE_LINE_BYTES: usize = crate::sse::MAX_SSE_LINE_BYTES;

/// Prefiltro barato (substring, sin parsear JSON) antes de construir el
/// `Value`. Solo estas dos familias de delta aportan algo al probe; el resto
/// (`input_json_delta`, `signature_delta`, `citations_delta`, ...) se
/// descarta sin coste de parseo.
const DELTA_MARKERS: [&str; 2] = ["thinking_delta", "text_delta"];

/// Un evento de razonamiento identificado en una línea `data:` de Anthropic,
/// con metadatos acotados (sin contenido).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReasoningProbe {
    /// Tipo de delta del vendor (`thinking_delta`, `text_delta`).
    pub delta_type: String,
    /// Índice del content block que emite el delta.
    pub block_index: Option<u64>,
    /// `estimated_tokens` del vendor: solo se conserva cuando es un entero
    /// positivo (mismo criterio que el traductor). `None` cuando falta, es
    /// 0, negativo, decimal, no numérico o no cabe en `i64`.
    pub estimated_tokens: Option<i64>,
    /// Longitud en bytes del texto de `thinking` (0 si está vacío o falta).
    /// Nunca se conserva el texto.
    pub thinking_len: usize,
    /// Longitud en bytes del texto de `text` (0 si está vacío o falta).
    /// Nunca se conserva el texto.
    pub text_len: usize,
}

impl ReasoningProbe {
    /// Razonamiento retenido por el vendor: `thinking` vacío con una
    /// estimación positiva. Es el caso que el traductor convierte en
    /// liveness; se registra para que la actividad no sea invisible.
    #[inline]
    pub fn is_hidden_progress(&self) -> bool {
        self.delta_type == "thinking_delta"
            && self.thinking_len == 0
            && self.estimated_tokens.is_some_and(|n| n > 0)
    }

    /// `thinking_delta` con texto visible: razonamiento que sí se reenvía al
    /// cliente. Sirve para distinguir "razonamiento visible" de "progreso
    /// oculto" sin mirar el contenido.
    #[inline]
    pub fn is_visible_reasoning(&self) -> bool {
        self.delta_type == "thinking_delta" && self.thinking_len > 0
    }
}

/// Contadores agregados de razonamiento por request, más el estado mínimo
/// del evento en curso. Aritmética saturante: un stream adversativo no puede
/// desbordarlos.
#[derive(Debug, Default, Clone)]
pub(crate) struct ReasoningProgress {
    /// True mientras un `event: content_block_delta` esté pendiente de su
    /// línea `data:`. Se guarda un flag, **no** el nombre del evento: ese
    /// texto lo controla el upstream y no se conserva. Un evento oversized
    /// queda fuera por comparación (nunca iguala a `content_block_delta`),
    /// con la misma semántica que el parser. Se resetea a `false` en línea
    /// vacía, igual que el parser real con su evento en curso.
    delta_pending: bool,
    /// Eventos de progreso oculto (`thinking` vacío + estimación positiva):
    /// los que el traductor convierte en liveness.
    pub hidden_events: u64,
    /// Eventos de razonamiento visible (`thinking` con texto).
    pub visible_reasoning_events: u64,
    /// Deltas de texto vistos durante la clasificación (grupo de control:
    /// el texto normal no debe inflar los contadores de razonamiento).
    pub text_delta_events: u64,
    /// Suma saturada de las estimaciones positivas observadas. Es una
    /// estimación del vendor, nunca uso facturado.
    pub estimated_tokens_sum: u64,
    /// Block index del primer evento de razonamiento observado.
    pub first_block_index: Option<u64>,
    /// `elapsed_ms` del primer evento de razonamiento observado.
    pub first_activity_ms: Option<u64>,
    /// Pings de keepalive vistos: no son actividad de razonamiento.
    pub ping_events: u64,
}

impl ReasoningProgress {
    /// Alimenta una línea SSE cruda y devuelve el probe de razonamiento, o
    /// `None` para cualquier otra cosa: líneas `event:`, `id:`, `retry:`,
    /// comentarios, líneas vacías, `data:` de eventos que no son
    /// `content_block_delta`, JSON malformado y tipos de delta desconocidos.
    ///
    /// Efectos laterales: actualiza `delta_pending` y el contador de pings.
    /// Los contadores de razonamiento los actualiza [`Self::record`], para
    /// que la clasificación y el cómputo puedan verificarse por separado.
    pub fn observe(&mut self, line: &str) -> Option<ReasoningProbe> {
        if line.len() > MAX_PROBE_LINE_BYTES {
            // Misma defensa que el parser: sin evento en curso fiable.
            self.delta_pending = false;
            return None;
        }
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            self.delta_pending = false;
            return None;
        }
        if let Some(event) = line.strip_prefix("event: ") {
            let event = event.trim();
            if event == "ping" {
                // El ping de Anthropic es `event: ping` + `data: {...}`:
                // contarlo en la línea de evento es inequívoco y no cuesta
                // ningún parseo. No es actividad de razonamiento.
                self.ping_events = self.ping_events.saturating_add(1);
            }
            // Prefijo `"event: "` con espacio y comparación exacta, igual que
            // `parse_anthropic_sse_stream_line`: así un evento oversized o
            // con formato raro queda fuera sin comprobaciones extra, y el
            // probe clasifica exactamente lo que el traductor traduciría.
            self.delta_pending = event == "content_block_delta";
            return None;
        }
        let Some(data) = line.strip_prefix("data: ") else {
            // `id:`, `retry:` y comentarios no llevan payload ni consumen el
            // evento en curso, igual que en `parse_anthropic_sse_stream_line`.
            return None;
        };
        // Emparejamiento de un solo uso: la línea `data:` consume el flag.
        // El traductor resuelve como `unknown` una línea `data:` que llega
        // tras el delimitador en blanco (que este probe no ve, porque
        // `decode_and_record_line` lo filtra) y la descarta; consumir aquí
        // evita contar duplicados que nunca se tradujeron.
        let pending = std::mem::take(&mut self.delta_pending);
        if !pending {
            return None;
        }
        if !DELTA_MARKERS.iter().any(|m| data.contains(m)) {
            return None;
        }
        let value: Value = serde_json::from_str(data).ok()?;
        probe_content_block_delta(&value)
    }

    /// Registra el resultado de clasificar una línea. `elapsed_ms` es el
    /// tiempo transcurrido del request en el momento de la línea.
    pub fn record(&mut self, probe: &ReasoningProbe, elapsed_ms: u64) {
        if probe.is_hidden_progress() {
            self.hidden_events = self.hidden_events.saturating_add(1);
            if let Some(n) = probe.estimated_tokens {
                // `n` ya está filtrado a `> 0`, así que el cast a `u64` es
                // seguro y la suma satura en vez de desbordar.
                self.estimated_tokens_sum = self.estimated_tokens_sum.saturating_add(n as u64);
            }
            self.note_first_activity(probe, elapsed_ms);
        } else if probe.is_visible_reasoning() {
            self.visible_reasoning_events = self.visible_reasoning_events.saturating_add(1);
            self.note_first_activity(probe, elapsed_ms);
        } else if probe.delta_type == "text_delta" {
            self.text_delta_events = self.text_delta_events.saturating_add(1);
        }
    }

    fn note_first_activity(&mut self, probe: &ReasoningProbe, elapsed_ms: u64) {
        if self.first_activity_ms.is_none() {
            self.first_activity_ms = Some(elapsed_ms);
            self.first_block_index = probe.block_index;
        }
    }

    /// True si se observó alguna actividad de razonamiento (oculta o
    /// visible) en el request.
    #[inline]
    pub fn saw_reasoning(&self) -> bool {
        self.first_activity_ms.is_some()
    }
}

fn probe_content_block_delta(value: &Value) -> Option<ReasoningProbe> {
    let delta = value.get("delta")?;
    let delta_type = delta.get("type").and_then(Value::as_str)?;
    if delta_type != "thinking_delta" && delta_type != "text_delta" {
        return None;
    }
    let thinking = delta.get("thinking").and_then(Value::as_str);
    let text = delta.get("text").and_then(Value::as_str);
    // `estimated_tokens` solo cuenta cuando es un entero positivo: 0,
    // negativos, decimales, strings y valores fuera de rango no afirman
    // progreso (mismo criterio exacto que el traductor —`Option<i64>` con
    // `> 0`—, para que el contador no diverja de la clasificación real).
    let estimated_tokens = delta
        .get("estimated_tokens")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0);
    Some(ReasoningProbe {
        delta_type: delta_type.to_string(),
        block_index: value.get("index").and_then(Value::as_u64),
        estimated_tokens,
        thinking_len: thinking.map_or(0, str::len),
        text_len: text.map_or(0, str::len),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/streaming_state__reasoning_progress.rs"]
mod tests;
