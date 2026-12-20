# openproxy ⚡

**Self-hosted LLM gateway that unifies, races, and failovers across multiple AI providers behind a single OpenAI-compatible API.**

[![CI](https://github.com/soyelmismo/openproxy/actions/workflows/ci.yml/badge.svg)](https://github.com/soyelmismo/openproxy/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/soyelmismo/openproxy)](https://github.com/soyelmismo/openproxy/releases)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)
[![Docker](https://img.shields.io/badge/ghcr.io-openproxy-blue)](https://github.com/soyelmismo/openproxy/pkgs/container/openproxy)

```text
               ┌─────────────────────────────────────────────────────────┐
               │    Your AI Client (Cursor, Cline, Continue, Scripts)    │
               └────────────────────────────┬────────────────────────────┘
                                            │ OpenAI /chat/completions API
                                            ▼
               ┌─────────────────────────────────────────────────────────┐
               │                        openproxy                        │
               │  [ Router | Combos | Parallel Race | Telemetry | Auth ] │
               └───────┬────────────────────┬────────────────────┬───────┘
                       │                    │                    │
                       ▼                    ▼                    ▼
             ┌───────────────────┐┌───────────────────┐┌───────────────────┐
             │    OpenCode Zen   ││      Gemini       ││    OpenRouter     │
             │   (Free / Fast)   ││   (1M Context)    ││   (Fallback)      │
             └───────────────────┘└───────────────────┘└───────────────────┘
```

![openproxy Dashboard](docs/dashboard-hero.png)

---

## Why openproxy?

- **Parallel Racing:** Query multiple providers in parallel. Stream the first valid response to your client and cancel losing requests.
- **Combos (Fallback Routing):** Chain models and accounts (`strict`, `round_robin`, `p2c`, `least_used`, `decision`). If provider A hits rate limits or errors, openproxy fails over to provider B.
- **Adaptive Target Reputation:** Self-healing routing tracks real-time success rates, timeouts, and latency percentiles to auto-penalize degraded models and predictively prune bad targets before routing.
- **Zero-Leak PII Privacy:** In-flight anonymization replaces sensitive data (names, emails, phone numbers, IPs, API keys) with synthetic placeholders, reconstituting them seamlessly in responses (unary & streaming SSE).
- **Self-Hosted & In-Process Inference:** Single binary with embedded SQLite, web dashboard, and optional native in-process ONNX decision router (Laya). No external databases, daemons, or telemetry.
- **Protocol Translation:** Translates requests and SSE streams between OpenAI (`/chat/completions`, `/responses`), Anthropic (`/messages`), and Google Gemini formats.
- **Proxy Engine & Cooldowns:** Scrapes upstream proxies, runs health checks, and enforces persistent per-provider rate-limit backoffs.
- **Drop-in Compatibility:** Point any OpenAI-compatible client (**Cursor, Cline, Roo Code, Continue, Claude Code, Antigravity CLI, LiteLLM, LangChain**) to openproxy by updating the base URL.

---

![openproxy Real-Time Charts & Live Logs](docs/live-charts.png)

---

## Key Features

- **⚡ OpenAI & Responses API:** Full support for `POST /v1/chat/completions` (streaming SSE and non-streaming), `POST /v1/responses`, and `GET /v1/models`.
- **🔌 Multi-Provider Support:** Built-in adapters for OpenRouter, MiniMax, OpenCode (Zen & Go), Ollama Cloud, Nous Research, NVIDIA NIM, Kilocode, Gemini (AI Studio + Cloud Code), Antigravity (+ CLI), Kiro, Cloudflare Workers AI, and custom endpoints.
- **🏁 Parallel Races:** Launch $N$ targets concurrently. First token wins; losing requests abort within configurable grace periods.
- **🔄 Combos & Load Balancing:** Group providers, models, and accounts into virtual models with weighted routing, power-of-two-choices (`p2c`), and nested sub-combos.
- **🧠 Semantic Decision Engine (Laya & Jev):** Prompt routing using CPU-optimized INT8 ONNX models ([`soyelmismo/laya-multilingual-onnx`](https://huggingface.co/soyelmismo/laya-multilingual-onnx)) in a sandboxed child worker (`libonnxruntime.so`), verified downloads and loading on demand, and automatic memory release after idle timeout. No external daemon required. See [Decision Engine Guide](docs/decision-engine.md).
- **📈 Adaptive Reputation & Predictive Skip:** Real-time provider reliability scoring ($p50/p95/p99$ latency, timeout penalties, error rates) that dynamically re-ranks combo targets and skips failing models ahead of time.
- **🔒 Zero-Leak PII Redaction & Restoration:** Reversible pseudonymization of emails, phone numbers, IP addresses, secrets/API keys, and person names with streaming Aho-Corasick reconstitution across chunk boundaries.
- **🛡️ Quota Protection & Circuit Breakers:** Automated quota threshold monitoring, account rotation, and fault detection with configurable per-account and per-target backoffs.
- **🌐 Proxy Rotation & Rate-Limit Isolation:** Proxy health tracking and isolated per-provider cooldowns on HTTP 429 responses.
- **📊 Embedded Dashboard:** Web UI (TypeScript + Lit + uPlot) bundled in the binary at `/admin`. Live WebSocket feed, throughput metrics, latency percentiles ($p50/p95/p99$), and cost tracking.
- **🔔 Notifications:** Alerts for discovered models, auto-activation rules, and drag-and-drop assignment to combos.
- **🔐 Encrypted Storage:** Upstream API keys and OAuth tokens are encrypted at rest with AES-256-GCM.
- **🗜️ Payload Compression (Lite & RTK):** System-prompt deduplication and CLI output compaction (`git`, `cargo`, `npm`, `docker`) to reduce token usage.

---

## Quick Start

### Option A: Docker (Recommended)

Run the official multi-arch image (`linux/amd64`, `linux/arm64`):

```bash
# Pull the latest image
docker pull ghcr.io/soyelmismo/openproxy:latest

# Run with a mounted config file and volume for SQLite data
# Bind the port to loopback only: this port serves the admin dashboard and
# admin API over plain HTTP. To expose it externally, put a TLS-terminating
# reverse proxy in front (see docker-compose.yml notes).
docker run -d \
  --name openproxy \
  -p 127.0.0.1:8787:8787 \
  -v $(pwd)/config.toml:/etc/openproxy/config.toml:ro \
  -v openproxy-data:/var/lib/openproxy \
  --restart unless-stopped \
  ghcr.io/soyelmismo/openproxy:latest
```

Or using **Docker Compose**:

```bash
cp config.example.toml config.toml
docker compose up -d
```

#### Reverse Proxy (Nginx, Caddy, Cloudflare)

When deploying behind a reverse proxy, forward client IP headers:

```nginx
location / {
    proxy_pass http://127.0.0.1:8787;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;

    # For WebSocket live logs (/admin/ws)
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
}
```

Reverse proxies (including loopback `127.0.0.1` / `::1`) are **not** trusted automatically — `server.trusted_proxies` starts empty by default. Configure `server.trusted_proxies` explicitly in `config.toml` for your local reverse proxy, Docker bridge, or private subnet:
```toml
[server]
trusted_proxies = ["127.0.0.1/32", "::1/128", "172.16.0.0/12", "10.0.0.0/8"]
```

---

### Option B: Pre-Built Binary

Download the executable for your architecture from [Releases](https://github.com/soyelmismo/openproxy/releases):

| Target | Platform |
| --- | --- |
| `x86_64-unknown-linux-gnu` | Linux (x86_64) |
| `aarch64-unknown-linux-gnu` | Linux (ARM64) |
| `x86_64-pc-windows-msvc` | Windows (x86_64) |
| `aarch64-apple-darwin` | macOS (Apple Silicon) |

```bash
# Extract and run
./openproxy --config config.toml
```

---

### Option C: Build from Source

Requirements: **Rust 1.80+**, **Node 20+**, and **pnpm**.

```bash
git clone https://github.com/soyelmismo/openproxy.git
cd openproxy

# 1. Build the embedded web dashboard
cd crates/openproxy-server/web && pnpm install && pnpm build && cd ../../..

# 2. Build the single binary
cargo build --release -p openproxy-server

# 3. Start openproxy
./target/release/openproxy --config config.toml
```

The dashboard is available at `http://127.0.0.1:8787/admin`.

---

## Usage

Point your AI tool (Cline, Cursor, Roo Code, Python, etc.) to openproxy:

```bash
curl http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer YOUR_OPENPROXY_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "gpt-4o",
    "messages": [{"role": "user", "content": "Hello world!"}],
    "stream": true
  }'
```

### Compatible Integrations

| Tool | Base URL Configuration |
| :--- | :--- |
| **Cursor / Cline / Roo Code** | `http://127.0.0.1:8787/v1` |
| **Claude Code** | `ANTHROPIC_BASE_URL="http://127.0.0.1:8787"` |
| **Antigravity CLI** | `OPENAI_BASE_URL="http://127.0.0.1:8787/v1"` |
| **Continue.dev** | `http://127.0.0.1:8787/v1` |
| **OpenAI Python SDK** | `client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key="...")` |
| **LangChain / LlamaIndex** | `openai_api_base="http://127.0.0.1:8787/v1"` |

---

## Documentation

- [`docs/decision-engine.md`](docs/decision-engine.md): Semantic decision routing, System One protocol, and CPU-optimized native Laya ONNX engine.
- [`docs/hierarchical-decision-routing.md`](docs/hierarchical-decision-routing.md): Hierarchical sub-combo tree evaluation and cascading classifiers.
- [`docs/architecture.md`](docs/architecture.md): System architecture, routing pipeline, and internals.
- [`docs/usage-persistence.md`](docs/usage-persistence.md): Usage backpressure, transactional writes, graceful shutdown, and durability limits.
- [`docs/mvp-spec.md`](docs/mvp-spec.md): Endpoint specifications, schema, and security models.
- [`docs/roadmap.md`](docs/roadmap.md): Post-MVP roadmap and planned capabilities.

---

## License

Licensed under the [GNU General Public License v3.0](LICENSE).
