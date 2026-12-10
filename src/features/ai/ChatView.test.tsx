import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { ChatView } from './ChatView';
import type { ChatSnapshot } from './chatTypes';

vi.mock('../../ui/i18n', () => ({ useI18n: () => ({ t: (korean: string, english?: string) => english ?? korean }) }));

function snapshot(): ChatSnapshot {
  return {
    workspace: { id: 'workspace', epoch: 3, environmentId: 'private-host', root: '/private/project' },
    provider: 'codex', model: 'model', reasoningEffort: '', account: { provider: 'codex', available: true, loggedIn: true, subscription: true },
    configuration: { models: [{ id: 'model', label: 'Model', reasoningEfforts: [] }], allowCustom: false, loading: false, instructions: false, executable: '', error: null },
    prompt: 'Explain this', busy: false, status: 'idle', taskId: '', sessionId: '', loginUrl: '', error: null,
    history: [], proposals: [], proposalBusy: [], context: {}, pages: [], historyPage: 'current.jsonl', settingsOpen: false,
    executionPermission: 'ask', executions: [],
  };
}
function markup(change: Partial<ChatSnapshot> = {}, detached = false, fontSize = 13) {
  return renderToStaticMarkup(<ChatView snapshot={{ ...snapshot(), ...change }} onAction={() => {}} detached={detached} fontSize={fontSize} />);
}

describe('compact explicit chat composer', () => {
  it('sends a ready request without a consent step and shows no project environment/path', () => {
    const html = markup();
    expect(html).not.toContain('type="checkbox"');
    expect(html).not.toContain('class="agent-context"');
    expect(html).not.toContain('private-host');
    expect(html).not.toContain('/private/project');
    expect(html).not.toContain('data-testid="agent-attachments"');
    expect(html).not.toMatch(/data-testid="agent-send" disabled=""/);
  });
  it('keeps send disabled without a prompt or a ready account', () => {
    expect(markup({ prompt: '  ' })).toMatch(/data-testid="agent-send" disabled=""/);
    expect(markup({ account: { provider: 'codex', available: true, loggedIn: true, subscription: false } })).toMatch(/data-testid="agent-send" disabled=""/);
  });
  it('renders source and PDF chips with quote descriptions, removal, and the same text size in either window', () => {
    const context = { sources: [{ path: 'sections/main.tex', startLine: 42, endLine: 45, text: 'Exact selected source', truncated: true }], pdfs: [{ buildId: 'build', page: 3, quote: 'Exact PDF quote' }] };
    for (const detached of [false, true]) {
      const html = markup({ context }, detached, 19);
      expect(html).toContain('data-chat-font-size="19"');
      expect(html).toContain('--chat-font-size:1.1875rem');
      expect(html).toContain('data-testid="agent-attachments"');
      expect(html).toContain('data-kind="source"');
      expect(html).toContain('data-kind="pdf"');
      expect(html).toContain('main.tex:42–45');
      expect(html).toContain('PDF 3');
      expect(html).toContain('aria-description="Exact selected source');
      expect(html).toContain('Only the beginning of the selection is attached');
      expect(html.match(/data-testid="agent-attachment-remove"/g)).toHaveLength(2);
      expect(html).not.toContain('/private/project');
    }
  });
});

describe('provider connection status and version errors', () => {
  it('shows installed and required versions instead of sign-in guidance on PROVIDER_PROTOCOL_UNSUPPORTED', () => {
    const unsupportedError = {
      code: 'PROVIDER_PROTOCOL_UNSUPPORTED',
      message: 'Installed claude: 2.1.299; required version: >= 2.1.300, < 3.0.0.',
      details: { provider: 'claude', installed: '2.1.299', required: '>= 2.1.300, < 3.0.0' },
    };
    const settingsHtml = markup({
      provider: 'claude',
      account: null,
      settingsOpen: true,
      configuration: { models: [], allowCustom: false, loading: false, instructions: true, executable: '', error: unsupportedError },
    });
    expect(settingsHtml).toContain('data-status="unsupported"');
    expect(settingsHtml).toContain('data-code="PROVIDER_PROTOCOL_UNSUPPORTED"');
    expect(settingsHtml).toContain('Unsupported CLI version');
    expect(settingsHtml).toContain('2.1.299');
    expect(settingsHtml).toContain('&gt;= 2.1.300, &lt; 3.0.0');
    expect(settingsHtml).not.toContain('Subscription sign-in required');
    expect(settingsHtml).not.toContain('Official sign-in');
    expect(settingsHtml).not.toContain('claude auth login');

    const chatHtml = markup({
      provider: 'claude',
      account: null,
      settingsOpen: false,
      configuration: { models: [], allowCustom: false, loading: false, instructions: false, executable: '', error: unsupportedError },
    });
    expect(chatHtml).toContain('Unsupported CLI version');
    expect(chatHtml).toContain('2.1.299');
    expect(chatHtml).not.toContain('Connect a subscription account and model.');
  });

  it('distinguishes unavailable CLI, generic check errors, sign-in required, and connected states', () => {
    const unavailableHtml = markup({
      provider: 'claude',
      account: { provider: 'claude', available: false, loggedIn: false, subscription: false, code: 'PROVIDER_UNAVAILABLE' },
      settingsOpen: true,
      configuration: { models: [], allowCustom: false, loading: false, instructions: false, executable: '', error: null },
    });
    expect(unavailableHtml).toContain('data-status="unavailable"');
    expect(unavailableHtml).toContain('CLI not found');
    expect(unavailableHtml).not.toContain('Subscription sign-in required');
    expect(unavailableHtml).not.toContain('Official sign-in');

    const timeoutHtml = markup({
      provider: 'claude',
      account: null,
      settingsOpen: true,
      configuration: { models: [], allowCustom: false, loading: false, instructions: false, executable: '', error: { code: 'PROVIDER_TIMEOUT', message: 'Timed out' } },
    });
    expect(timeoutHtml).toContain('data-status="error"');
    expect(timeoutHtml).toContain('Connection check failed');
    expect(timeoutHtml).not.toContain('Subscription sign-in required');
    expect(timeoutHtml).not.toContain('Official sign-in');

    const loginHtml = markup({
      provider: 'claude',
      account: { provider: 'claude', available: true, loggedIn: false, subscription: false, version: '2.1.337', code: 'AUTH_REQUIRED' },
      settingsOpen: true,
      configuration: { models: [], allowCustom: false, loading: false, instructions: true, executable: '', error: null },
    });
    expect(loginHtml).toContain('data-status="loginRequired"');
    expect(loginHtml).toContain('Subscription sign-in required');
    expect(loginHtml).toContain('Official sign-in');
    expect(loginHtml).toContain('claude auth login');
    expect(loginHtml).toContain('2.1.337');

    const readyHtml = markup({
      provider: 'claude',
      account: { provider: 'claude', available: true, loggedIn: true, subscription: true, version: '2.1.337' },
      settingsOpen: true,
      configuration: { models: [{ id: 'claude-sonnet-5-5', label: 'Claude Sonnet 5.5', reasoningEfforts: [] }], allowCustom: false, loading: false, instructions: false, executable: '', error: null },
    });
    expect(readyHtml).toContain('data-status="ready"');
    expect(readyHtml).toContain('Subscription connected');
    expect(readyHtml).toContain('2.1.337');
    expect(readyHtml).not.toContain('Official sign-in');
  });
});
