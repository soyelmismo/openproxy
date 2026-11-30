// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render } from 'lit-html';
import {
  createInitialPlaygroundState,
  setPlaygroundAudioFile,
  revokePlaygroundAudioUrl,
} from './shared.js';
import { generateCurlCommand } from './curl.js';
import { renderFormattedResponse } from './formatted-response.js';
import { renderAudioWorkspace } from './index.js';
import { clearPlayground } from './studio-header.js';

describe('playground cURL key masking', () => {
  const SECRET = 'sk-admin-super-secret-token-987654321';

  it('masks bearer secret when maskKey is true and preserves it when omitted', () => {
    const st = createInitialPlaygroundState();
    st.keySource = 'custom';
    st.customApiKey = SECRET;
    st.selectedModelId = 'gpt-4o';

    const masked = generateCurlCommand(st, { maskKey: true });
    expect(masked).not.toContain(SECRET);
    expect(masked).toContain('Authorization: Bearer <YOUR_API_KEY>');

    const unmasked = generateCurlCommand(st);
    expect(unmasked).toContain(`Authorization: Bearer ${SECRET}`);
  });

  it('never renders the plaintext bearer secret in the error banner DOM', () => {
    const st = createInitialPlaygroundState();
    st.keySource = 'custom';
    st.customApiKey = SECRET;
    st.selectedModelId = 'gpt-4o';
    st.responseError = 'HTTP 502 Bad Gateway';
    st.currentMetrics.statusCode = 502;

    const host = document.createElement('div');
    render(renderFormattedResponse(st), host);

    expect(host.innerHTML).not.toContain(SECRET);
    expect(host.textContent).not.toContain(SECRET);
    expect(host.textContent).toContain('Authorization: Bearer <YOUR_API_KEY>');
  });
});

describe('playground audio Blob URL lifecycle', () => {
  let createSpy: ReturnType<typeof vi.spyOn>;
  let revokeSpy: ReturnType<typeof vi.spyOn>;
  let seq = 0;

  beforeEach(() => {
    seq = 0;
    if (typeof URL.createObjectURL !== 'function') {
      Object.defineProperty(URL, 'createObjectURL', {
        writable: true,
        configurable: true,
        value: () => 'blob:mock',
      });
    }
    if (typeof URL.revokeObjectURL !== 'function') {
      Object.defineProperty(URL, 'revokeObjectURL', {
        writable: true,
        configurable: true,
        value: () => undefined,
      });
    }
    createSpy = vi.spyOn(URL, 'createObjectURL').mockImplementation(() => `blob:audio-${++seq}`);
    revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);
  });

  afterEach(() => {
    createSpy.mockRestore();
    revokeSpy.mockRestore();
  });

  it('does not call URL.createObjectURL on re-renders with the same audioFile', () => {
    const st = createInitialPlaygroundState();
    const file = new File([new Uint8Array([1, 2, 3])], 'clip.mp3', { type: 'audio/mpeg' });
    setPlaygroundAudioFile(st, file);

    expect(createSpy).toHaveBeenCalledTimes(1);
    expect(st.audioObjectUrl).toBe('blob:audio-1');

    const host = document.createElement('div');
    render(renderAudioWorkspace(st), host);
    render(renderAudioWorkspace(st), host);
    render(renderAudioWorkspace(st), host);

    expect(createSpy).toHaveBeenCalledTimes(1);
    const audioEl = host.querySelector('audio');
    expect(audioEl?.getAttribute('src')).toBe('blob:audio-1');
  });

  it('revokes the previous Blob URL when replacing, clearing, or unmounting', () => {
    const st = createInitialPlaygroundState();
    st.modality = 'audio';
    const file1 = new File([new Uint8Array([1])], 'one.mp3', { type: 'audio/mpeg' });
    const file2 = new File([new Uint8Array([2])], 'two.mp3', { type: 'audio/mpeg' });

    setPlaygroundAudioFile(st, file1);
    expect(st.audioObjectUrl).toBe('blob:audio-1');
    expect(revokeSpy).not.toHaveBeenCalled();

    // Replacing file revokes the first URL and allocates a new one.
    setPlaygroundAudioFile(st, file2);
    expect(revokeSpy).toHaveBeenCalledWith('blob:audio-1');
    expect(st.audioObjectUrl).toBe('blob:audio-2');

    // Clearing the audio playground revokes the active URL.
    clearPlayground(st);
    expect(revokeSpy).toHaveBeenCalledWith('blob:audio-2');
    expect(st.audioFile).toBeNull();
    expect(st.audioObjectUrl).toBeNull();

    // Unmount helper revokes an active URL without dropping audioFile.
    setPlaygroundAudioFile(st, file1);
    expect(st.audioObjectUrl).toBe('blob:audio-3');
    revokePlaygroundAudioUrl(st);
    expect(revokeSpy).toHaveBeenCalledWith('blob:audio-3');
    expect(st.audioObjectUrl).toBeNull();
  });
});
