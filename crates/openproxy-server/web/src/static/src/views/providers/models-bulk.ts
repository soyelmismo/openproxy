// views/providers/models-bulk.ts — provider-wide bulk toggle & modality tagging.
// Per-row selection bulk actions (enable, disable, test, delete) live in
// `handlers/model-handlers/bulk.ts`.

import { state } from '../../state/index.js';
import { api } from '../../state/api.js';
import { requestUpdate } from '../../state/reactive.js';
import { showToast } from '../../components/toast.js';
import { showApiError } from '../../lib/ui-utils.js';
import { showConfirm } from '../../lib/show-confirm.js';

export async function onBulkToggleModels(
  providerId: string,
  active: boolean,
): Promise<void> {
  const models = (state.models || []).filter(
    (m) => m.provider_id === providerId,
  );
  const customCount = models.filter((m) => m.custom).length;
  const toToggleCount = models.filter((m) => !m.custom && m.active !== active)
    .length;
  if (toToggleCount === 0) {
    showToast('Nothing to toggle.', 'info');
    return;
  }
  const msg = active
    ? `Enable ${toToggleCount} non-custom models? (${customCount} custom models will not be touched)`
    : `Disable ${toToggleCount} non-custom models? (${customCount} custom models will not be touched)`;
  if (
    !(await showConfirm({
      title: active ? 'Enable models' : 'Disable models',
      message: msg,
      confirmLabel: active ? 'Enable' : 'Disable',
    }))
  )
    return;
  try {
    await api('/models/bulk-toggle', {
      method: 'POST',
      body: JSON.stringify({ provider_id: providerId, active }),
    });
    state.models = (await api(
      '/models?provider_id=' + encodeURIComponent(providerId),
    )) as typeof state.models;
    state.modelsComplete = false;
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, 'Error');
  }
}

export async function onBulkSetModalitySelected(newType: string): Promise<void> {
  const ids = Array.from(state.selectedModels).map((n) => Number(n));
  if (ids.length === 0) return;
  try {
    await Promise.all(
      ids.map((rowId) =>
        api(`/models/${rowId}`, {
          method: 'PATCH',
          body: JSON.stringify({ model_type: newType }),
        }),
      ),
    );
    for (const rowId of ids) {
      const m = (state.models || []).find((x) => x.row_id === rowId);
      if (m) m.model_type = newType;
    }
    showToast(`Tagged ${ids.length} models as ${newType}`, 'success');
    requestUpdate();
  } catch (err: unknown) {
    showApiError(err, 'Error');
  }
}
