#!/usr/bin/env bash
# scripts/rebuild-and-restart.sh
#
# Build openproxy (release) y reinicia el servicio systemd que lo sirve en
# producción.
#
# Convenciones asumidas (basadas en /etc/systemd/system/openproxy.service):
#   - Proyecto y target/ viven en $PROJECT_DIR (raíz del repositorio por defecto).
#   - Binario: $PROJECT_DIR/target/release/openproxy.
#   - Servicio systemd: openproxy.
#
# El dashboard SPA es parte del binario openproxy: el frontend (TypeScript +
# lit-html en crates/openproxy-server/web/) se compila con `pnpm build` ANTES
# de `cargo build`, porque `rust-embed` embeda el árbol `dist/` en el binario
# en tiempo de compilación. El server sirve la API (/v1/*, /admin/api/*) y
# el dashboard SPA (/admin/*) en el mismo puerto — no hay binario separado.
#
# Uso:
#   ./scripts/rebuild-and-restart.sh                    # build (con payments) + restart
#   ./scripts/rebuild-and-restart.sh --no-restart       # solo build
#   ./scripts/rebuild-and-restart.sh --project /path    # override proyecto
#   ./scripts/rebuild-and-restart.sh --features "..."   # features extra (override manual)
#   ./scripts/rebuild-and-restart.sh --allow-dirty      # permitir build con árbol git sucio

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
# Production build uses DEFAULT features only. `--all-features` used to be the
# default here and it silently compiled three non-production features into the
# shipped binary:
#   - dev-auth-bypass   (OP-20) a switch that disables the ENTIRE admin auth
#                       surface; the crate deliberately gates it behind an
#                       explicit opt-in so a plain build cannot ship it.
#   - benchmark-sql / benchmark-profile  per-lock instrumentation on the DB
#                       writer path, meant for the standalone bench harness.
#   - bench-tls-hook    extends the TLS trust store from
#                       OPENPROXY_BENCH_CA_PEM.
# `laya-engine` is a default feature, so dropping --all-features does not lose
# it. Pass --features explicitly if a one-off build really needs more.
#
# Payments flag file: if `payments.local` exists at the repo root, the build
# enables the on-chain payments/credits subsystem (feature `payments` of
# openproxy-server). The file is untracked (see .gitignore) — this checkout
# runs the paid product while the public repo ships without it.
FEATURES=""
DO_RESTART=1
ALLOW_DIRTY=0
LOG_PREFIX="[rebuild]"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-restart)  DO_RESTART=0; shift ;;
    --allow-dirty) ALLOW_DIRTY=1; shift ;;
    --project)     PROJECT_DIR="$2"; shift 2 ;;
    --features)    FEATURES="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,23p' "$0"
      exit 0 ;;
    *)
      echo "$LOG_PREFIX argumento desconocido: $1" >&2
      exit 2 ;;
  esac
done

# Feature set de producción: los builds de producto llevan SIEMPRE payments
# (checkout/créditos), automáticamente — sin depender de payments.local ni de
# recordar el flag a mano. Un caller puede forzar otro set pasando --features
# explícito. Las features dev/bench (dev-auth-bypass, benchmark-sql,
# benchmark-profile, bench-tls-hook) siguen excluidas del default: ver OP-20.
if [[ -z "$FEATURES" ]]; then
  FEATURES="--features openproxy-server/payments"
fi

# Security guard (OP-20): production deploy script must NEVER build with
# dev-auth-bypass or --all-features (which enables dev-auth-bypass).
if [[ "$FEATURES" == *dev-auth-bypass* || "$FEATURES" == *--all-features* ]]; then
  echo "$LOG_PREFIX ERROR: forbidden feature/flag in --features ($FEATURES): dev-auth-bypass and --all-features are blocked in production builds" >&2
  exit 1
fi

log() { echo "$LOG_PREFIX $(date +%H:%M:%S) $*"; }
die() { echo "$LOG_PREFIX ERROR: $*" >&2; exit 1; }

[[ -d "$PROJECT_DIR" ]]  || die "PROJECT_DIR no existe: $PROJECT_DIR"
[[ -f "$PROJECT_DIR/Cargo.toml" ]] || die "no hay Cargo.toml en $PROJECT_DIR"

cd "$PROJECT_DIR"
log "pwd=$(pwd)  features=$FEATURES  restart=$DO_RESTART"

# Cabecera: qué vamos a compilar
log "git: $(git rev-parse --short HEAD) on $(git branch --show-current)"
dirty_count=$(git status --porcelain | wc -l | tr -d ' ')
log "working tree: ${dirty_count} cambios sucios"
if [[ "$dirty_count" -gt 0 && "$ALLOW_DIRTY" -ne 1 ]]; then
  die "árbol git sucio (${dirty_count} cambios). Haz commit/stash antes de desplegar o pasa --allow-dirty explícitamente."
fi

# --- Build ---------------------------------------------------------------
# 1) Frontend TS bundle: el frontend vive en
#    crates/openproxy-server/web/ y su `pnpm build` emite a
#    src/static/dist/app.js (esbuild) + .d.ts (tsc --emitDeclarationOnly).
#    El dist/ está en .gitignore, hay que regenerarlo en cada build, ANTES
#    de que cargo compila el binario (rust-embed lo embeda en compile time).
WEB_DIR="$PROJECT_DIR/crates/openproxy-server/web"
if [[ -d "$WEB_DIR" && -f "$WEB_DIR/package.json" ]]; then
  # pnpm puede no estar en el PATH default del script (ej. corre bajo sudo
  # con un PATH limpio). Buscamos en las rutas comunes antes de fallar.
  if ! command -v pnpm >/dev/null 2>&1; then
    for pnpm_dir in "$HOME/.local/share/pnpm" /usr/local/bin /usr/bin; do
      if [[ -x "$pnpm_dir/pnpm" ]]; then
        export PATH="$pnpm_dir:$PATH"
        log "pnpm encontrado en $pnpm_dir, agregado al PATH"
        break
      fi
    done
  fi
  if ! command -v pnpm >/dev/null 2>&1; then
    die "pnpm no está en PATH; instalá con 'npm i -g pnpm' o 'corepack enable' y reintentá"
  fi
  log "pnpm install --frozen-lockfile  (en $WEB_DIR)"
  PNPM_ERR=$(mktemp)
  # Security (OP-24): keep pnpm's minimum-release-age supply-chain guard ON
  # and keep the lockfile frozen. A production deploy script must fail loudly
  # on a desynchronized lockfile instead of silently pulling unvetted
  # packages that end up embedded in the binary via rust-embed.
  if ! (cd "$WEB_DIR" && pnpm install --frozen-lockfile) >"$PNPM_ERR" 2>&1; then
    cat "$PNPM_ERR" >&2
    rm -f "$PNPM_ERR"
    die "pnpm install falló (lockfile desincronizado: ejecutá 'pnpm install' manualmente, revisá el lockfile y comitealo; NO se degrada --frozen-lockfile ni minimum-release-age en deploy)"
  fi
  rm -f "$PNPM_ERR"
  log "pnpm build  (esbuild emite a $WEB_DIR/src/static/dist/)"
  # The web bundle must match the Rust feature: with the payments flag the
  # checkout/credits chunks ship; otherwise the public (payments-free) bundle.
  if [[ "$FEATURES" == *payments* ]]; then
    (cd "$WEB_DIR" && pnpm run build)
  else
    (cd "$WEB_DIR" && OP_PAYMENTS=0 pnpm run build)
  fi
  # Sanity check: app.js (esbuild bundle) + 2 .d.ts files que demuestran
  # que tsc caminó todo el source tree (esbuild inlinea todo en app.js,
  # así que los .js por módulo no se emiten más).
  for f in dist/app.js dist/lib/escape.d.ts dist/handlers/registry.d.ts; do
    [[ -f "$WEB_DIR/src/static/$f" ]] \
      || die "build no emitió $f en $WEB_DIR/src/static/$f; corré 'cd $WEB_DIR && pnpm build' a mano para ver el error"
  done
  log "pnpm build OK (dist/app.js, lib/escape.d.ts, handlers/registry.d.ts presentes)"
else
  log "saltando frontend TS: $WEB_DIR no existe o no tiene package.json"
fi

BIN_PATH="$PROJECT_DIR/target/release/openproxy"
DEPLOY_BIN="$BIN_PATH"
BACKUP_BIN=""
if [[ "$DO_RESTART" -eq 1 ]] && command -v systemctl >/dev/null; then
  EXEC_BIN=$(sudo systemctl cat openproxy.service 2>/dev/null \
    | sed -n 's/^ExecStart=//p' | awk '{print $1}')
  EXEC_BIN=$(printf '%s' "$EXEC_BIN" | sed 's/^[-+@!]*//')
  if [[ -n "$EXEC_BIN" && -d "$(dirname "$EXEC_BIN")" ]]; then
    DEPLOY_BIN="$EXEC_BIN"
  fi
  if [[ -x "$DEPLOY_BIN" ]]; then
    BACKUP_BIN="${DEPLOY_BIN}.prev"
    log "respaldando binario actual: $DEPLOY_BIN -> $BACKUP_BIN"
    sudo cp -f "$DEPLOY_BIN" "$BACKUP_BIN"
  fi
fi

rollback_if_available() {
  local reason="$1"
  if [[ -n "$BACKUP_BIN" && -x "$BACKUP_BIN" ]]; then
    log "ROLLBACK: $reason — restaurando $BACKUP_BIN -> $DEPLOY_BIN"
    sudo install -m 755 "$BACKUP_BIN" "$DEPLOY_BIN" || true
    sudo systemctl restart openproxy.service || true
  fi
  die "$reason"
}

# 2) Build del binario. --workspace cubre todo; el servicio sólo arranca
#    openproxy, pero el resto de las crates del workspace debe compilar
#    (core, server, api-client, types, db, compression, adapters, pipeline).
log "cargo build --workspace $FEATURES --release"
cargo build --workspace $FEATURES --release

# Sanity check: el binario que systemctl va a arrancar existe.
[[ -x "$BIN_PATH" ]] || die "binario esperado no existe o no es ejecutable: $BIN_PATH"
log "bin OK: $BIN_PATH ($(stat -c %s "$BIN_PATH") bytes, mtime $(stat -c %y "$BIN_PATH" | cut -d. -f1))"

# --- Install ----------
# El servicio systemd puede ejecutar el binario de OTRO árbol (deploy
# canónico) distinto de $PROJECT_DIR. Si ExecStart no apunta al binario que
# acabamos de compilar, lo instalamos ahí antes del restart: reiniciar sin
# instalar levantaría la build vieja creyendo que deployamos la nueva.
if [[ "$DO_RESTART" -eq 1 && -n "$DEPLOY_BIN" && "$DEPLOY_BIN" != "$BIN_PATH" && -d "$(dirname "$DEPLOY_BIN")" ]]; then
  log "instalando binario: $BIN_PATH -> $DEPLOY_BIN"
  sudo install -m 755 "$BIN_PATH" "$DEPLOY_BIN"
fi

# --- Restart -------------------------------------------------------------
if [[ "$DO_RESTART" -eq 0 ]]; then
  log "--no-restart: servicio NO reiniciado"
  exit 0
fi

if ! command -v systemctl >/dev/null; then
  die "systemctl no disponible; re-ejecuta con --no-restart o expone el servicio manualmente"
fi

log "systemctl daemon-reload"
sudo systemctl daemon-reload

log "systemctl restart openproxy.service"
sudo systemctl restart openproxy.service

# Estado final.
log "--- status final ---"
sudo systemctl --no-pager --full status openproxy.service | sed -n '1,5p' || true

# Activo = running?
svc_active=$(sudo systemctl is-active openproxy.service || true)
log "is-active: openproxy=$svc_active"

[[ "$svc_active" == "active" ]] || rollback_if_available "openproxy no quedó active (=$svc_active). Revisa: journalctl -u openproxy -n 50"

# Sonda de disponibilidad HTTP: asegura que el puerto 8787 esté activo y sirva el dashboard
log "verificando respuesta HTTP del dashboard admin (/admin)..."
ready=0
for i in {1..30}; do
  http_code=$(curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:8787/admin || true)
  if [[ "$http_code" == "200" || "$http_code" == "307" ]]; then
    ready=1
    log "dashboard admin respondiendo (HTTP $http_code en intento $i)"
    break
  fi
  sleep 0.5
done

if [[ "$ready" -ne 1 ]]; then
  sudo journalctl -u openproxy -n 50 --no-pager
  rollback_if_available "el dashboard admin no respondió en http://127.0.0.1:8787/admin tras 15 segundos"
fi

# Warm the local Laya worker. Use a provider-qualified model: bare names only resolve combos.
(
  sleep 1
  KEY=$(grep -E '^\s*api_key:' /root/.hermes/config.yaml 2>/dev/null | head -1 | awk '{print $2}')
  if [[ -n "$KEY" ]]; then
    curl -s -X POST http://127.0.0.1:8787/v1/systemone \
      -H "Authorization: Bearer $KEY" \
      -H "Content-Type: application/json" \
      -d '{"model":"laya/laya","state":"warmup","questions":{"q":{"type":"choice","options":["yes","no"]}}}' >/dev/null 2>&1 || true
  fi
) &

# --- Cloudflare cache purge (entry bundles de tokens.<domain>) -------------
# El dist se embebe en el binario y los entry bundles (app.js/app.css)
# conservan el nombre entre deploys: si el edge de la zona guarda un objeto
# stale, los usuarios sirven el panel viejo aunque el origin ya tenga la
# build nueva (el origin manda cache-control: no-cache en entries e
# immutable en chunks con hash, pero un objeto cacheado antes de ese header
# sobrevive hasta que expira o se purga). Purge quirúrgico por URL de las
# entradas, nunca purge_everything de la zona.
#
# No-fatal: sin token o con error de API el deploy queda válido y el script
# avisa para purgar a mano. Fuentes del token, en orden:
#   1. $CLOUDFLARE_API_TOKEN (sesión/cron con token exportado)
#   2. $HOME/.config/cloudflare/purge-token (primera línea, chmod 600)
#      — token con permiso Zone.Cache Purge sobre la zona del panel.
CF_ZONE_DOMAIN="${CF_ZONE_DOMAIN:-listo.click}"
purge_token="${CLOUDFLARE_API_TOKEN:-}"
purge_token_file="${CF_PURGE_TOKEN_FILE:-${HOME:-/root}/.config/cloudflare/purge-token}"
if [[ -z "$purge_token" && -f "$purge_token_file" ]]; then
  read -r purge_token < "$purge_token_file" || purge_token=""
  purge_token="${purge_token//[[:space:]]/}"
fi

if [[ -n "$purge_token" ]]; then
  log "cloudflare purge: resolviendo zone id de $CF_ZONE_DOMAIN"
  zone_id=$(curl -s -H "Authorization: Bearer $purge_token" \
    "https://api.cloudflare.com/client/v4/zones?name=$CF_ZONE_DOMAIN" \
    | python3 -c 'import sys,json
try:
    d=json.load(sys.stdin); print(d["result"][0]["id"] if d.get("result") else "")
except Exception:
    print("")' || true)
  if [[ -n "$zone_id" ]]; then
    files_json='["https://tokens.'"$CF_ZONE_DOMAIN"'/admin","https://tokens.'"$CF_ZONE_DOMAIN"'/admin/dist/app.js","https://tokens.'"$CF_ZONE_DOMAIN"'/admin/dist/app.css","https://tokens.'"$CF_ZONE_DOMAIN"'/admin/dist/theme-init.js","https://tokens.'"$CF_ZONE_DOMAIN"'/checkout","https://tokens.'"$CF_ZONE_DOMAIN"'/checkout.js"]'
    purge_res=$(curl -s -X POST \
      -H "Authorization: Bearer $purge_token" -H "Content-Type: application/json" \
      "https://api.cloudflare.com/client/v4/zones/$zone_id/purge_cache" \
      -d "{\"files\": $files_json}" \
      | python3 -c 'import sys,json
try:
    d=json.load(sys.stdin); print("ok" if d.get("success") else json.dumps(d.get("errors"))[:200])
except Exception as e:
    print("bad-response: " + str(e)[:120])' || true)
    if [[ "$purge_res" == "ok" ]]; then
      log "cloudflare purge OK (entry bundles de tokens.$CF_ZONE_DOMAIN)"
    else
      log "AVISO: cloudflare purge falló ($purge_res) — purga a mano o los usuarios verán el bundle viejo hasta que expire el edge cache"
    fi
  else
    log "AVISO: no se resolvió zone id de $CF_ZONE_DOMAIN (token sin permiso zone:read o API caída) — skip purge"
  fi
else
  log "AVISO: sin CLOUDFLARE_API_TOKEN ni $purge_token_file — skip cloudflare purge"
fi

log "OK ✅  openproxy corriendo con la build nueva"
