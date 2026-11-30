// views/playground/index.ts — orchestrator. Owns the single PlaygroundState
// instance, the cross-cutting lifecycle (`mountPlayground`, imported by
// router.ts, and `renderPlayground`), the Ctrl+Enter shortcut, and the
// per-modality workspace dispatch. Executors live in executors.ts / chat.ts;
// inspector sub-views in formatted-response.ts and metrics-bar.ts.

import { html, nothing, type TemplateResult } from 'lit-html';
import { state } from '../../state/index.js';
import { api } from '../../state/api.js';
import { requestUpdate } from '../../state/reactive.js';
import { createView } from '../../lib/view-utils.js';
import { icons } from '../../lib/icons.js';
import { t } from '../../i18n/index.js';
import type { Model, Provider, Account, Combo } from '../../lib/types/api.js';
import type { PlaygroundState } from './shared.js';
import {
  createInitialPlaygroundState,
  bindPlaygroundState,
  setPlaygroundAudioFile,
  revokePlaygroundAudioUrl,
} from './shared.js';
import { executeRequest } from './dispatcher.js';
import { isFullAdmin } from '../../state/auth.js';
import { renderStudioHeader } from './studio-header.js';
import { renderChatWorkspace } from './chat.js';
import { renderImageStudioWorkspace } from './image.js';
import { renderDecisionWorkspace } from './decision.js';
import {
  renderResponseInspector,
  renderInspectorSidebar,
  ensureDefaultModel,
} from './inspector.js';
import {
  consumeHandoffIntoState,
  hasPlaygroundHandoff,
} from '../../lib/playground-loader.js';

export type { ModalityType, ChatMessageRole } from './shared.js';
export type { ResponseTab, ChatMessage, RequestMetrics, StreamChunkItem } from './shared.js';


const stateInternal: PlaygroundState = createInitialPlaygroundState();
bindPlaygroundState(stateInternal);

export { stateInternal as playgroundState };


function renderEmbeddingWorkspace(st: PlaygroundState): TemplateResult {
  return html`
    <div class="playground-workspace-column">
      <div class="playground-card">
        <div class="playground-card-header">
          <h3>${t('playground.embedding.title')}</h3>
          <button
            class="button small"
            @click=${() => {
              st.embeddingInput =
                'Vector databases allow semantic similarity search across embeddings.';
              requestUpdate();
            }}
          >
            ${t('playground.embedding.sample_text')}
          </button>
        </div>

        <div class="field">
          <div style="display: flex; justify-content: space-between; align-items: center;">
            <label class="field-label">${t('playground.embedding.input_text')}</label>
            <label class="playground-switch-label" style="font-size: var(--fs-xs);">
              <input
                type="checkbox"
                ?checked=${st.embeddingIsArray}
                @change=${(e: Event) => {
                  st.embeddingIsArray = (e.target as HTMLInputElement).checked;
                  requestUpdate();
                }}
              />
              <span>${st.embeddingIsArray ? t('playground.embedding.batch_mode') : t('playground.embedding.single_string')}</span>
            </label>
          </div>
          <textarea
            rows="6"
            placeholder=${t('playground.embedding.placeholder')}
            .value=${st.embeddingInput}
            @input=${(e: Event) => {
              st.embeddingInput = (e.target as HTMLTextAreaElement).value;
            }}
          ></textarea>
        </div>
      </div>

      ${renderResponseInspector(st)}
    </div>
  `;
}

export function renderAudioWorkspace(st: PlaygroundState): TemplateResult {
  return html`
    <div class="playground-workspace-column">
      <div class="playground-card">
        <div class="playground-card-header">
          <h3>${t('playground.audio.title')}</h3>
        </div>

        <div class="field">
          <label class="field-label">${t('playground.audio.upload_label')}</label>
          <div class="playground-file-dropzone">
            <input
              type="file"
              accept="audio/*"
              @change=${(e: Event) => {
                const input = e.target as HTMLInputElement;
                if (input.files && input.files[0]) {
                  setPlaygroundAudioFile(st, input.files[0]);
                  requestUpdate();
                }
              }}
            />
            ${st.audioFile
              ? html`
                  <div class="playground-file-info">
                    <strong>${t('playground.audio.selected')}</strong> ${st.audioFile.name} (${Math.round(st.audioFile.size / 1024)} KB)
                    ${st.audioObjectUrl
                      ? html`<audio controls src=${st.audioObjectUrl} style="margin-top: var(--space-2); width: 100%;"></audio>`
                      : nothing}
                  </div>
                `
              : html`<p class="text-muted">${icons.audio()} ${t('playground.audio.dropzone')}</p>`}
          </div>
        </div>

        <div class="field" style="margin-top: var(--space-2);">
          <label class="field-label">${t('playground.audio.prompt_label')}</label>
          <input
            type="text"
            placeholder=${t('playground.audio.prompt_placeholder')}
            .value=${st.audioPrompt}
            @input=${(e: Event) => {
              st.audioPrompt = (e.target as HTMLInputElement).value;
            }}
          />
        </div>
      </div>

      ${renderResponseInspector(st)}
    </div>
  `;
}

function renderPlayground(): TemplateResult {
  const st = stateInternal;

  if (st.loadError) {
    return html`
      <div class="page-header"><h2>${t('playground.title')}</h2></div>
      <div class="banner banner-error">${st.loadError}</div>
    `;
  }

  let workspace: TemplateResult;
  const modality = st.modality;
  if (modality === 'chat') {
    workspace = renderChatWorkspace(st);
  } else if (modality === 'image') {
    workspace = renderImageStudioWorkspace(st);
  } else if (modality === 'embedding') {
    workspace = renderEmbeddingWorkspace(st);
  } else if (modality === 'audio') {
    workspace = renderAudioWorkspace(st);
  } else {
    workspace = renderDecisionWorkspace(st);
  }

  return html`
    <div class="playground-studio-wrapper">
      ${renderStudioHeader(st, {
        executeRequest: () => executeRequest(st, ensureDefaultModel),
        ensureDefaultModel,
      })}

      <div class="playground-studio-grid">
        <div class="playground-main-area">
          ${workspace}
        </div>

        ${renderInspectorSidebar(st)}
      </div>
    </div>
  `;
}

// Ctrl+Enter (or Cmd+Enter) runs the request.

function handleGlobalKeydown(e: KeyboardEvent): void {
  if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
    const active = document.activeElement;
    if (active && (active.tagName === 'TEXTAREA' || active.tagName === 'INPUT' || active.tagName === 'BODY')) {
      e.preventDefault();
      if (!stateInternal.isLoading) {
        void executeRequest(stateInternal, ensureDefaultModel);
      }
    }
  }
}

function handleRunShortcut(): void {
  if (!stateInternal.isLoading) {
    void executeRequest(stateInternal, ensureDefaultModel);
  }
}


export async function mountPlayground(
  target?: HTMLElement | null | string,
): Promise<(() => void) | void> {
  const container = (target instanceof HTMLElement) ? target : document.getElementById("main");
  stateInternal.loadError = null;
  if (stateInternal.audioFile && !stateInternal.audioObjectUrl) {
    setPlaygroundAudioFile(stateInternal, stateInternal.audioFile);
  }
  window.addEventListener('keydown', handleGlobalKeydown);
  window.addEventListener('playground:run', handleRunShortcut);

  // Consume a handoff payload from the log-detail modal ("Send to playground")
  // before the first render, so the restored request paints on the first frame.
  let handoffApplied = false;
  if (hasPlaygroundHandoff()) {
    const providerId = stateInternal.selectedProviderId || undefined;
    handoffApplied = consumeHandoffIntoState(stateInternal, providerId);
  }

  const cleanup = await createView(
    renderPlayground,
    async () => {
      // Tenant (non-admin) sessions can only load the model list: the admin
      // catalogs (providers/combos/keys/accounts) 403 for them. Their
      // playground runs with routing defaults (any provider, auto routing,
      // session identity) and the admin-only inspector fields stay hidden.
      const admin = isFullAdmin();
      // Tenant keys read the key-filtered catalog (same view as /v1/models,
      // plus pricing) and get it normalized to the admin Model shape.
      const toTenantModel = (e: Record<string, unknown>): Model => {
        const id = String(e['id'] ?? '');
        const slash = id.indexOf('/');
        const isVirtual = slash <= 0;
        const provider = slash > 0 ? id.slice(0, slash) : '';
        const bare = slash > 0 ? id.slice(slash + 1) : id;
        const caps = (e['capabilities'] && typeof e['capabilities'] === 'object')
          ? e['capabilities'] as Record<string, boolean>
          : {};
        const enabled = Object.entries(caps).filter(([, v]) => v === true).map(([k]) => k);
        return {
          row_id: -1,
          provider_id: isVirtual ? '' : provider,
          model_id: bare,
          display_name: (e['display_name'] as string | null) ?? id,
          target_format: 'openai',
          discovered_at: (e['created'] as string) ?? '',
          expires_at: null,
          timeout_overrides_json: null,
          active: true,
          last_test_status: null,
          last_test_at: null,
          custom: false,
          context_length: (e['context_length'] as number | null) ?? null,
          max_output_tokens: (e['max_output_tokens'] as number | null) ?? null,
          capabilities_json: JSON.stringify(enabled),
          family: (e['family'] as string | null) ?? null,
          model_type: (e['type'] as string) || 'chat',
          input_modalities_json: JSON.stringify((e['input_modalities'] as string[]) ?? []),
          output_modalities_json: JSON.stringify((e['output_modalities'] as string[]) ?? []),
        } as unknown as Model;
      };
      const [models, providers, combos, keys, accounts] = await Promise.all([
        admin
          ? api('/models') as Promise<Model[]>
          : (api('/models/catalog') as Promise<{ data: Record<string, unknown>[] }>)
              .then((r) => (Array.isArray(r?.data) ? r.data : [])).then((rows) => rows.map(toTenantModel)),
        admin && state.providers.length === 0 ? api('/providers') as Promise<Provider[]> : Promise.resolve(state.providers),
        admin && state.combos.length === 0 ? api('/combos') as Promise<Combo[]> : Promise.resolve(state.combos),
        admin && state.apiKeys.length === 0 ? api('/keys') as Promise<typeof state.apiKeys> : Promise.resolve(state.apiKeys),
        admin && state.accounts.length === 0 ? api('/accounts') as Promise<Account[]> : Promise.resolve(state.accounts),
      ]);
      state.models = models;
      state.modelsComplete = true;
      state.providers = providers;
      state.combos = combos;
      state.apiKeys = keys;
      state.accounts = accounts;

      // Never let restored admin-only selections leak into a tenant session.
      if (!admin) {
        stateInternal.keySource = 'session';
        stateInternal.selectedApiKeyId = null;
        stateInternal.selectedApiKeyPrefix = '';
        stateInternal.selectedProviderId = '';
        stateInternal.selectedAccountId = '';
      }

      if (handoffApplied) {
        // The payload's model must survive ensureDefaultModel, which would
        // otherwise snap the selection to the first entry of the filtered list.
        const restored = stateInternal.selectedModelId;
        ensureDefaultModel(stateInternal);
        if (restored) stateInternal.selectedModelId = restored;
      } else {
        ensureDefaultModel(stateInternal);
      }
    },
    (msg) => {
      stateInternal.loadError = msg;
    },
    container,
  );

  return () => {
    window.removeEventListener('keydown', handleGlobalKeydown);
    window.removeEventListener('playground:run', handleRunShortcut);
    revokePlaygroundAudioUrl(stateInternal);
    if (cleanup) cleanup();
  };
}