import { expect, it, vi } from 'vitest';
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { ChatHeader } from './ChatHeader';
import { COMMAND_MAP } from '../../lib/transport/command-map';
import { useChatStore, type ConversationWithTags } from '../../stores/chat';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('../../lib/transport', () => ({ getTransport: () => ({ invoke }) }));
vi.mock('./ScopeEditor', () => ({ ScopeEditor: () => null }));

function CurrentHeader() {
  const conversation = useChatStore(s => s.currentConversation)!;
  return createElement(ChatHeader, { conversation, onBack: () => {} });
}

it('can abandon a failed manual summary but not a frozen close-out', async () => {
  const previous = useChatStore.getState();
  const container = document.createElement('div');
  const root = createRoot(container);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const chat: ConversationWithTags = { id: 'failed-summary', title: null, created_at: '', updated_at: '',
    is_archived: false, tags: [], message_count: 3, last_message_preview: null, soul_id: 'TestSoul',
    atomic_chat_state: { backend: 'api', phase: 'closing', active: null, preview_id: 'p',
      recap: { request_message_id: 'control', outcome: { status: 'failed', error: 'Offline' } } } };
  const end = vi.fn();
  useChatStore.setState({ currentConversation: chat, endMemuSession: end });
  invoke.mockReset().mockResolvedValue({ enabled: true });
  try {
    await act(async () => root.render(createElement(CurrentHeader)));
    const cancel = () => [...container.querySelectorAll('button')].find(b => b.textContent === 'Cancel');
    expect(cancel()).toBeDefined();
    await act(async () => cancel()!.click());
    expect(end).toHaveBeenCalledWith({ action: 'cancel', preview_id: 'p' });
    await act(async () => useChatStore.setState({ currentConversation: { ...chat,
      atomic_chat_state: { ...chat.atomic_chat_state!, preview_id: undefined } } }));
    expect(cancel()).toBeUndefined();
  } finally {
    await act(async () => root.unmount());
    useChatStore.setState(previous);
    vi.unstubAllGlobals();
  }
});

it.each([[false, true], [true, false], [true, true], [false, false]])(
  'reviews the saved summary before sending conversation=%s summary=%s', async (conversation, summary) => {
    const previous = useChatStore.getState();
    const container = document.createElement('div');
    const root = createRoot(container);
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const chat: ConversationWithTags = { id: 'test-chat', title: null, created_at: '', updated_at: '',
      is_archived: false, tags: [], message_count: 2, last_message_preview: null,
      user_id: 'TestOwner', soul_id: 'Paper Moon', atomic_chat_state: { backend: 'api', phase: 'open', active: null } };
    useChatStore.setState({ currentConversation: { ...chat } });
    const posts: unknown[] = [];
    let preview = 0;
    invoke.mockReset().mockImplementation(async (command, args) => {
      if (command === 'get_memu_review_status') return { enabled: true };
      if (command === 'get_conversation') return { ...chat, messages: [] };
      const body = COMMAND_MAP[command].transformArgs!(args) as { action: string };
      posts.push(body);
      const pending = body.action === 'preview';
      const cancelled = body.action === 'cancel';
      chat.atomic_chat_state = { backend: 'api', active: null, preview_id: pending ? String(preview + 1) : undefined,
        phase: pending ? 'closing' : cancelled ? 'open' : 'closed' };
      return pending ? { status: 'preview', preview_id: String(++preview), summary: 'Saved summary ' + preview }
        : { status: cancelled ? 'cancelled' : 'ended' };
    });
    const click = async (parent: Element, label: string) => act(async () => {
      [...parent.querySelectorAll('button')].find(button => button.textContent === label)!.click();
    });
    const modal = () => document.querySelector('[data-modal]')!;
    try {
      await act(async () => root.render(createElement(CurrentHeader)));
      await click(container, 'End Session');
      expect(posts).toStrictEqual([{ conversation_id: chat.id, action: 'preview' }]);
      expect(modal().textContent).toContain("Send to Paper Moon's working context and Memorize");
      expect(modal().textContent).toContain('Saved summary 1');
      await click(modal(), 'Cancel');
      expect(posts[1]).toStrictEqual({ conversation_id: chat.id, action: 'cancel', preview_id: '1' });
      expect(modal()).toBeNull();
      expect(useChatStore.getState().currentConversation?.atomic_chat_state?.phase).toBe('open');
      await click(container, 'End Session');
      expect(modal().textContent).toContain('Saved summary 2');
      expect(modal().textContent!.indexOf('Saved summary 2')).toBeLessThan(modal().textContent!.indexOf('Conversation'));
      const boxes = [...modal().querySelectorAll<HTMLInputElement>('input[type=checkbox]')];
      expect(boxes.map(box => box.checked)).toEqual([false, true]);
      await act(async () => {
        if (conversation) boxes[0].click();
        if (!summary) boxes[1].click();
      });
      await click(modal(), 'End Session');
      expect(posts.slice(2)).toStrictEqual([{ conversation_id: chat.id, action: 'preview' },
        { conversation_id: chat.id, action: 'confirm', preview_id: '2',
          send_conversation: conversation, send_summary: summary }]);
      expect(modal()).toBeNull();
      expect(useChatStore.getState().currentConversation?.atomic_chat_state?.phase).toBe('closed');
    } finally {
      await act(async () => root.unmount());
      useChatStore.setState(previous);
      vi.unstubAllGlobals();
    }
  });

it('reopens review only on Retry and drops the preview when another tab cancels', async () => {
  const previous = useChatStore.getState();
  const container = document.createElement('div');
  const root = createRoot(container);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const chat: ConversationWithTags = { id: 'empty-chat', title: null, created_at: '', updated_at: '',
    is_archived: false, tags: [], message_count: 0, last_message_preview: null, soul_id: 'Paper Moon',
    atomic_chat_state: { backend: 'api', phase: 'closing', active: null, preview_id: "empty" } };
  useChatStore.setState({ currentConversation: chat });
  invoke.mockReset().mockResolvedValueOnce({ enabled: true })
    .mockResolvedValueOnce({ status: 'preview', preview_id: 'empty', summary: null })
    .mockResolvedValueOnce({ ...chat, messages: [] });
  try {
    await act(async () => root.render(createElement(CurrentHeader)));
    expect(document.querySelector('[data-modal]')).toBeNull();
    await act(async () => {
      [...container.querySelectorAll('button')].find(b => b.textContent === 'Retry close-out')!.click();
    });
    expect(invoke.mock.calls[1]).toEqual(['end_memu_session', { conversationId: chat.id, action: 'preview' }]);
    const modal = document.querySelector('[data-modal]')!;
    expect(modal.textContent).toContain('No summary');
    expect(modal.querySelectorAll('input')[1].disabled).toBe(true);
    await act(async () => useChatStore.setState({ currentConversation: { ...chat,
      atomic_chat_state: { backend: 'api', phase: 'open', active: null } } }));
    await act(async () => useChatStore.setState({ currentConversation: chat }));
    expect(document.querySelector('[data-modal]')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    useChatStore.setState(previous);
    vi.unstubAllGlobals();
  }
});

it.each([false, true])('keeps managed End available even when status fails (%s), and hides it when closed', async (offline) => {
  invoke.mockReset();
  if (offline) invoke.mockRejectedValue(new Error('Status unavailable'));
  else invoke.mockResolvedValue({ enabled: true });
  const previous = useChatStore.getState();
  const rootElement = document.createElement('div');
  const root = createRoot(rootElement);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const conversation: ConversationWithTags = { id: 'test-chat', title: 'Test', created_at: '', updated_at: '',
    is_archived: false, tags: [], message_count: 1, last_message_preview: null,
    atomic_chat_state: { backend: 'api', phase: 'open', active: { user_message_id: 'user', status: 'running', error: null } },
    context_meter: { estimated_tokens: 1234, limit_tokens: 180000, usable_tokens: 200000 },
  };
  useChatStore.setState({ isStreaming: true, isEndingSession: false });
  const render = async (value: ConversationWithTags) => {
    await act(async () => root.render(createElement(ChatHeader, { conversation: value, onBack: () => {} })));
  };
  try {
    await render(conversation);
    expect(rootElement.textContent).toContain('Estimated context:');
    expect(rootElement.textContent).toContain('API mode');
    expect(rootElement.querySelector('[title="Required source for this chat\'s AI responses."]')).not.toBeNull();
    // This Happy DOM version incorrectly clamps meter property getters to 1.
    expect(rootElement.querySelector('meter')?.getAttribute('max')).toBe('180000');
    expect(rootElement.querySelector('meter')?.getAttribute('value')).toBe('1234');
    const end = [...rootElement.querySelectorAll('button')].find(button => button.textContent === 'End Session')!;
    expect(end.disabled).toBe(false);
    await render({ ...conversation, atomic_chat_state: { ...conversation.atomic_chat_state!, phase: 'closing' } });
    expect(rootElement.textContent).toContain('Retry close-out');
    await render({ ...conversation, atomic_chat_state: { ...conversation.atomic_chat_state!, phase: 'closed' } });
    expect(rootElement.textContent).not.toContain('End Session');
    expect(rootElement.textContent).not.toContain('Retry close-out');
  } finally {
    await act(async () => root.unmount());
    useChatStore.setState(previous);
    vi.unstubAllGlobals();
  }
});
