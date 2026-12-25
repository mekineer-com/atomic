import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AtomWithTags } from '../../stores/atoms';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const transport = vi.hoisted(() => ({
  invoke: vi.fn(),
  listeners: new Map<string, (payload: unknown) => void>(),
  subscribe: vi.fn((event: string, callback: (payload: unknown) => void) => {
    transport.listeners.set(event, callback);
    return () => { transport.listeners.delete(event); };
  }),
}));

vi.mock('../../lib/transport', () => ({ getTransport: () => transport }));
vi.mock('../../lib/openalma-identity', () => ({
  currentIdentity: () => ({ userId: 'Fictional User', soulId: 'Fictional Soul' }),
}));
vi.mock('../../hooks', () => ({
  useInlineEditor: () => ({
    editContent: '', editSourceUrl: '', editTags: [], saveStatus: 'idle', editorRevision: 0,
    startEditing: vi.fn(), setEditContent: vi.fn(), setEditSourceUrl: vi.fn(), setEditTags: vi.fn(),
    saveNow: vi.fn(), flushDraft: vi.fn(),
  }),
}));
vi.mock('../canvas/MiniGraphPreview', () => ({ MiniGraphPreview: () => null }));
vi.mock('../memu/EntityManager', () => ({
  MemoryEntityControls: ({ entityNames = [], onUpdated, readOnly, active }: {
    entityNames?: string[]; onUpdated: (atom: AtomWithTags) => void; readOnly?: boolean; active?: boolean;
  }) => <>
    <div data-entity-links data-picker-active={active}>{entityNames.join(', ')}</div>
    <button disabled={readOnly} onClick={async () => {
      onUpdated(await transport.invoke('detach_memu_entity', { memoryId: 'm1', entityId: 'old' }));
    }}>Detach entity</button>
  </>,
}));
vi.mock('../../lib/api', () => ({ findSimilarAtoms: vi.fn().mockResolvedValue([]) }));
vi.mock('@atomic-editor/editor', () => ({ AtomicCodeMirrorEditor: () => null, wikiLinks: () => ({}) }));
vi.mock('@atomic-editor/editor/code-languages', () => ({ ATOMIC_CODE_LANGUAGES: [] }));

import { useAtomsStore } from '../../stores/atoms';
import { useUIStore } from '../../stores/ui';
import { AtomReader } from './AtomReader';

const memory = (content: string, updatedAt: string): AtomWithTags => ({
  id: 'memory:m1',
  content,
  title: content,
  snippet: content,
  source_url: null,
  source: null,
  published_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: updatedAt,
  approved_at: null,
  embedding_status: 'complete',
  tagging_status: 'complete',
  kind: 'captured',
  tags: [],
  dossier_usages: [],
});

function ReaderHarness({ current = true, atomId = 'memory:m1', initialEditing = false }: {
  current?: boolean; atomId?: string; initialEditing?: boolean;
}) {
  const retired = useUIStore(state => Boolean(state.tabs[0]?.retired));
  return <AtomReader atomId={atomId} viewKey={`tab-1:${atomId}`} tabId="tab-1" active={current} current={current} retired={retired} initialEditing={initialEditing} />;
}

afterEach(() => {
  transport.invoke.mockReset();
  transport.listeners.clear();
  useAtomsStore.setState({ atoms: [] });
  useUIStore.setState({ tabs: [], activeTabId: null, nextTabOrdinal: 1 });
});

describe('AtomReader historical memories', () => {
  it('opens a retained citation read-only and shows missing after hard deletion', async () => {
    const atom = { ...memory('Retained fictional prose', '2026-01-01T00:00:00Z'), historical: true,
      source: 'episode', published_at: '2024-02-29T00:00:00+12:00' };
    transport.invoke.mockResolvedValueOnce(atom).mockRejectedValueOnce(new Error('memory not found'));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<AtomReader atomId={atom.id} viewKey="citation" initialEditing />); });
      expect(container.textContent).toContain('Older version');
      expect([...container.querySelectorAll('p')].some(p => p.textContent === '2024-02-29')).toBe(true);
      const summary = container.querySelector('textarea');
      expect(summary?.value).toBe(atom.content);
      expect(summary?.readOnly).toBe(true);
      expect([...container.querySelectorAll('button')].some(button =>
        /approve|save|delete|detach/i.test(`${button.textContent} ${button.getAttribute('aria-label') ?? ''}`),
      )).toBe(false);
      await act(async () => {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true }));
      });
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => { transport.listeners.get('memu-memory-deleted')?.({ id: atom.id }); });
      expect(container.textContent).toContain('Atom not found');
      expect(container.querySelector('textarea')).toBeNull();
    } finally {
      await act(async () => { root.unmount(); });
    }
  });
});

it.each(['day', 'type'])('saves just the memory %s without resending the wording', async field => {
  const atom = { ...memory('Fictional visit', '2026-01-01T00:00:00Z'), source: 'social',
    approved_at: '2026-01-01T00:00:00Z', published_at: '2024-02-29T00:00:00+12:00' };
  const changes = field === 'day' ? { day: null } : { memory_type: 'knowledge' };
  transport.invoke.mockResolvedValueOnce(atom).mockResolvedValue(
    field === 'day' ? { ...atom, published_at: null } : { ...atom, source: 'knowledge' });
  const container = document.createElement('div');
  const root = createRoot(container);
  try {
    await act(async () => { root.render(<AtomReader atomId={atom.id} viewKey={`correct-${field}`} />); });
    const day = container.querySelector<HTMLInputElement>('input[type="date"]')!;
    expect(day.value).toBe('2024-02-29');
    await act(async () => {
      if (field === 'day') {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(day, '');
        day.dispatchEvent(new Event('input', { bubbles: true }));
      } else {
        const type = container.querySelector<HTMLSelectElement>('select[aria-label="Memory type"]')!;
        type.value = 'knowledge';
        type.dispatchEvent(new Event('change', { bubbles: true }));
      }
    });
    await act(async () => { [...container.querySelectorAll('button')].find(b => b.textContent === 'Save')!.click(); });
    expect(transport.invoke).toHaveBeenCalledWith('update_memory_summary',
      { id: atom.id, ...changes, displayed_summary: atom.content });
  } finally {
    await act(async () => { root.unmount(); });
  }
});

describe('AtomReader stale snapshots', () => {
  it('updates a clean day and type, then protects a type draft against an outside date edit', async () => {
    const original = { ...memory('Fictional text', '2026-01-01T00:00:00Z'), source: 'profile' };
    const edited = { ...original, source: 'knowledge', published_at: '2024-02-29' };
    transport.invoke.mockResolvedValueOnce(original).mockResolvedValueOnce(edited)
      .mockResolvedValueOnce({ ...edited, published_at: null });
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const refresh = () => act(async () => { transport.listeners.get('atom-updated')?.({ id: original.id }); });
      await refresh();
      const type = container.querySelector<HTMLSelectElement>('select[aria-label="Memory type"]')!;
      expect(type.value).toBe('knowledge');
      expect(container.querySelector<HTMLInputElement>('input[type="date"]')?.value).toBe('2024-02-29');
      await act(async () => {
        type.value = 'episode';
        type.dispatchEvent(new Event('change', { bubbles: true }));
      });
      await refresh();
      expect(type.value).toBe('episode');
      expect(type.disabled).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([{ source: 'knowledge' }, { source_role: 'environment', speaker_label: null }, { published_at: '2024-02-29' }])(
    'keeps a read-only draft when memory metadata changed elsewhere: %o', async change => {
    const atom = { ...memory('Fictional text', '2026-01-01T00:00:00Z'), source: 'profile', source_role: 'peer', speaker_label: 'Guest' };
    transport.invoke.mockResolvedValueOnce(atom).mockResolvedValue({ ...atom, ...change });
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const draft = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Fictional draft');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { transport.listeners.get('atom-updated')?.({ ...atom, ...change }); });
      expect(draft.readOnly).toBe(true);
      expect(draft.value).toBe('Fictional draft');
      expect(container.textContent).toContain('Guest');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('offers Retry for an initial outage instead of calling the memory missing', async () => {
    transport.invoke.mockRejectedValueOnce(new Error('Fictional service outage'))
      .mockResolvedValueOnce(memory('Recovered fictional prose', '2026-01-01T00:00:00Z'));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<AtomReader atomId="memory:m1" viewKey="retry" />); });
      expect(container.querySelector('[role="alert"]')?.textContent).toContain('Fictional service outage');
      expect(container.textContent).not.toContain('Atom not found');
      await act(async () => { [...container.querySelectorAll('button')].find(button => button.textContent === 'Retry')!.click(); });
      expect(container.querySelector('textarea')?.value).toBe('Recovered fictional prose');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('revalidates a deletion notice without losing a draft (dirty=%s)', async dirty => {
    transport.invoke.mockResolvedValueOnce(memory('Original prose', '2026-01-01T00:00:00Z')).mockResolvedValueOnce(null);
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      if (dirty) await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:m1' }); });
      expect(Boolean(useUIStore.getState().tabs[0].retired)).toBe(dirty);
      if (dirty) {
        expect(textarea.value).toBe('Fictional draft');
        expect(textarea.readOnly).toBe(true);
      } else expect(container.textContent).toContain('Atom not found');
      expect(transport.invoke).toHaveBeenCalledTimes(2);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('settles loading without fetching when mounted as a retired snapshot', async () => {
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<AtomReader atomId="memory:m1" viewKey="retired" retired />); });
      expect(container.textContent).toContain('Atom not found');
      expect(transport.invoke).not.toHaveBeenCalled();
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('refetches links from stripped events without changing prose or retiring a draft (dirty=%s)', async dirty => {
    const original = { ...memory('Original prose', '2026-01-01T00:00:00Z'), entity_ids: ['entity:old'], entity_names: ['Old link'] };
    transport.invoke.mockResolvedValueOnce(original).mockResolvedValueOnce({
      ...original, entity_ids: ['entity:new'], entity_names: ['New link'],
    });
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      if (dirty) await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { transport.listeners.get('atom-updated')?.(memory('Event without entity metadata', original.updated_at)); });
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe(dirty ? 'Fictional draft' : 'Original prose');
      expect(textarea.readOnly).toBe(false);
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
      expect(transport.invoke).toHaveBeenCalledTimes(2);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each(['old-first', 'new-first'])('keeps fresh link detail over an initial read (%s)', async order => {
    let old!: (value: AtomWithTags) => void;
    let fresh!: (value: AtomWithTags) => void;
    transport.invoke.mockImplementationOnce(() => new Promise(resolve => { old = resolve; }))
      .mockImplementationOnce(() => new Promise(resolve => { fresh = resolve; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      for (const read of order === 'old-first' ? ['old', 'new'] : ['new', 'old']) {
        await act(async () => {
          const value = memory('Original prose', '2026-01-01T00:00:00Z');
          if (read === 'old') old({ ...value, entity_names: ['Old link'], entity_ids: ['entity:old'] });
          else fresh({ ...value, entity_names: ['New link'], entity_ids: ['entity:new'] });
        });
      }
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each(['before', 'after'])('ignores an initial read error superseded by event detail (%s the newer read)', async order => {
    let failOld!: (error: Error) => void;
    let finishNew!: (value: AtomWithTags) => void;
    transport.invoke.mockImplementationOnce(() => new Promise((_resolve, reject) => { failOld = reject; }))
      .mockImplementationOnce(() => new Promise(resolve => { finishNew = resolve; }));
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      const fail = async () => act(async () => { failOld(new Error('Obsolete initial error')); });
      if (order === 'before') {
        await fail();
        expect(container.textContent).not.toContain('Atom not found');
      }
      await act(async () => { finishNew({ ...memory('Current prose', '2026-01-01T00:00:00Z'), entity_names: ['New link'], entity_ids: ['entity:new'] }); });
      if (order === 'after') await fail();
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
      expect(errors).not.toHaveBeenCalled();
    } finally {
      await act(async () => { root.unmount(); });
      errors.mockRestore();
    }
  });

  it.each([false, true])('uses newer canonical event detail over a pending prose read (dirty=%s)', async dirty => {
    const original = memory('Original prose', '2026-01-01T00:00:00Z');
    let finishProse!: (value: AtomWithTags) => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise(resolve => { finishProse = resolve; }))
      .mockResolvedValueOnce({ ...memory('External prose', '2026-01-02T00:00:00Z'), entity_ids: ['entity:new'], entity_names: ['New link'] });
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      if (dirty) await act(async () => {
        const textarea = container.querySelector('textarea')!;
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { useAtomsStore.setState({ atoms: [memory('External prose', '2026-01-02T00:00:00Z')] }); });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      await act(async () => { finishProse(memory('External prose', '2026-01-02T00:00:00Z')); });
      expect(container.querySelector('textarea')?.value).toBe(dirty ? 'Fictional draft' : 'External prose');
      expect(Boolean(useUIStore.getState().tabs[0].retired)).toBe(dirty);
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe(dirty ? '' : 'New link');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('discards obsolete link reads and does not refresh a retired snapshot', async () => {
    let old!: (value: AtomWithTags) => void;
    const original = memory('Original prose', '2026-01-01T00:00:00Z');
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise(resolve => { old = resolve; }))
      .mockResolvedValueOnce({ ...original, entity_ids: ['entity:new'], entity_names: ['New link'] });
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      await act(async () => {
        transport.listeners.get('atom-updated')?.({ id: 'memory:m1' });
        transport.listeners.get('atom-updated')?.({ id: 'memory:m1' });
      });
      await act(async () => { old({ ...original, entity_ids: [], entity_names: [] }); });
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
      await act(async () => { useUIStore.getState().retireTab('tab-1'); });
      const reads = transport.invoke.mock.calls.length;
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      expect(transport.invoke).toHaveBeenCalledTimes(reads);
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each(['success', 'failure'])('refreshes notifications received during Save after its %s', async outcome => {
    const original = { ...memory('Original prose', '2026-01-01T00:00:00Z'), entity_ids: ['entity:old'], entity_names: ['Old link'] };
    const saved = { ...memory('Fictional draft', '2026-01-02T00:00:00Z'), entity_ids: ['entity:old'], entity_names: ['Old link'] };
    let finish!: (value: AtomWithTags) => void;
    let fail!: (error: Error) => void;
    let finishRefresh!: (value: AtomWithTags) => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise((resolve, reject) => { finish = resolve; fail = reject; }))
      .mockImplementationOnce(() => new Promise(resolve => { finishRefresh = resolve; }));
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')!.click(); });
      expect(textarea.readOnly).toBe(true);
      await act(async () => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true })); });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      await act(async () => { if (outcome === 'success') finish(saved); else fail(new Error('Fictional save failure')); });
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('Old link');
      // Save has rendered before the pending read completes, so its baseline guard is exercised.
      expect(transport.invoke).toHaveBeenCalledTimes(3);
      await act(async () => { finishRefresh({ ...(outcome === 'success' ? saved : original), entity_ids: ['entity:new'], entity_names: ['New link'] }); });
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(false);
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each(['during', 'after'])('keeps a notification read that completes %s a failing Save', async order => {
    const original = { ...memory('Original prose', '2026-01-01T00:00:00Z'), entity_ids: ['entity:old'], entity_names: ['Old link'] };
    const linked = { ...original, entity_ids: ['entity:new'], entity_names: ['New link'] };
    let finishRead!: (value: AtomWithTags) => void;
    let failSave!: (error: Error) => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise(resolve => { finishRead = resolve; }))
      .mockImplementationOnce(() => new Promise((_resolve, reject) => { failSave = reject; }))
      .mockResolvedValueOnce(linked);
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      await act(async () => { [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')!.click(); });
      if (order === 'during') {
        await act(async () => { finishRead(linked); });
        expect(container.querySelector('[data-entity-links]')?.textContent).toBe('Old link');
      }
      await act(async () => { failSave(new Error('Fictional save failure')); });
      if (order === 'after') await act(async () => { finishRead(linked); });
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(false);
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
      expect(transport.invoke.mock.calls.filter(([command]) => command === 'get_atom_by_id')).toHaveLength(order === 'during' ? 3 : 2);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('revalidates unchanged-timestamp links after returning from history (dirty=%s)', async dirty => {
    const original = { ...memory('Original prose', '2026-01-01T00:00:00Z'), entity_ids: ['entity:old'], entity_names: ['Old link'] };
    transport.invoke.mockResolvedValueOnce(original)
      .mockResolvedValueOnce({ ...original, entity_ids: ['entity:new'], entity_names: ['New link'] });
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      if (dirty) await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { root.render(<ReaderHarness current={false} />); });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('Old link');
      await act(async () => { root.render(<ReaderHarness />); });
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      expect(container.querySelector('[data-entity-links]')?.textContent).toBe('New link');
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe(dirty ? 'Fictional draft' : 'Original prose');
      expect(textarea.readOnly).toBe(false);
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('keeps Cancel closed with initialEditing true and does not collapse an edit returned to baseline', async () => {
    const category = { ...memory('Original dossier', '2026-01-01T00:00:00Z'), id: 'category:c1', summaries_revision: 1 };
    transport.invoke.mockResolvedValue(category);
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<AtomReader atomId={category.id} viewKey={category.id} initialEditing />); });
      const textarea = [...container.querySelectorAll('textarea')].find(input => input.value === category.content)!;
      for (const text of ['Fictional edit', category.content]) {
        await act(async () => {
          Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, text);
          textarea.dispatchEvent(new Event('input', { bubbles: true }));
        });
      }
      expect(container.contains(textarea)).toBe(true);
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Discard this fictional edit');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Cancel')!.click();
      });
      expect(container.querySelector('textarea')).toBeNull();
      await act(async () => { root.render(<AtomReader atomId={category.id} viewKey={category.id} initialEditing />); });
      expect(container.querySelector('textarea')).toBeNull();
      expect([...container.querySelectorAll('button')].some(button => button.textContent === 'Edit')).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('updates clean memory text without retiring its tab', async () => {
    transport.invoke
      .mockResolvedValueOnce(memory('original memory', '2026-01-01T00:00:00Z'))
      .mockResolvedValueOnce(memory('external memory', '2026-01-02T00:00:00Z'));
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      await act(async () => { useAtomsStore.setState({ atoms: [memory('external memory', '2026-01-02T00:00:00Z')] }); });
      expect(container.querySelector('textarea')?.value).toBe('external memory');
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('keeps adopting workspace callback updates when noncurrent', async () => {
    const atom = { ...memory('Fictional workspace note', '2026-01-01T00:00:00Z'), id: 'workspace-callback-control' };
    transport.invoke.mockResolvedValue(atom);
    const retryTagging = useAtomsStore.getState().retryTagging;
    useAtomsStore.setState({ retryTagging: vi.fn().mockResolvedValue(undefined) });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness atomId={atom.id} />); });
      await act(async () => { root.render(<ReaderHarness atomId={atom.id} current={false} />); });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Auto-tag')!.click();
      });
      expect(container.textContent).toContain('Tagging...');
    } finally {
      await act(async () => { root.unmount(); });
      useAtomsStore.setState({ retryTagging });
    }
  });

  it.each(['refresh', 'link'])('discards a pending %s response after its item is buried, then checks the draft on return', async source => {
    let finishRefresh!: (value: AtomWithTags) => void;
    let finishReturn!: (value: AtomWithTags) => void;
    transport.invoke
      .mockResolvedValueOnce(memory('original memory', '2026-01-01T00:00:00Z'))
      .mockImplementationOnce(() => new Promise(resolve => { finishRefresh = resolve; }))
      .mockImplementationOnce(() => new Promise(resolve => { finishReturn = resolve; }));
    useUIStore.setState({
      tabs: [{ id: 'tab-1', stack: [{ type: 'atom', atomId: 'memory:m1', tagId: null, highlightText: null, editing: false }], stackIndex: 0, ordinal: 1 }],
      activeTabId: 'tab-1',
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        if (source === 'refresh') useAtomsStore.setState({ atoms: [memory('external memory', '2026-01-02T00:00:00Z')] });
        else [...container.querySelectorAll('button')].find(button => button.textContent === 'Detach entity')!.click();
      });
      await act(async () => {
        useUIStore.getState().openReader('entity:old');
        root.render(<ReaderHarness current={false} />);
      });
      await act(async () => { finishRefresh(memory('external memory', '2026-01-02T00:00:00Z')); });
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
      expect(useUIStore.getState().tabs[0].stack[1]).toMatchObject({ atomId: 'entity:old' });
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(false);
      await act(async () => {
        useUIStore.getState().tabBack();
        root.render(<ReaderHarness />);
      });
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe('Fictional draft');
      await act(async () => { finishReturn(memory('external memory', '2026-01-02T00:00:00Z')); });
      expect(useUIStore.getState().tabs[0].retired).toBe(true);
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true].flatMap(dirty => [
    'memory not found', 'HTTP 404: memory not found', null, 'historical', 'Fictional network unavailable',
  ].map(error => ({ dirty, error }))))('revalidates retained history without losing a draft ($dirty, $error)', async ({ dirty, error }) => {
    transport.invoke.mockResolvedValueOnce(memory('original memory', '2026-01-01T00:00:00Z'));
    if (error === 'historical') transport.invoke.mockResolvedValueOnce({ ...memory('original memory', '2026-01-01T00:00:00Z'), historical: true });
    else if (error === null) transport.invoke.mockResolvedValueOnce(null);
    else transport.invoke.mockRejectedValueOnce(error);
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      if (dirty) await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Unsaved fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { root.render(<ReaderHarness current={false} />); });
      await act(async () => { root.render(<ReaderHarness />); });
      const missing = error !== 'Fictional network unavailable';
      expect(useUIStore.getState().tabs[0].retired === true).toBe(dirty && missing);
      if (error === 'historical' && !dirty) {
        expect(container.textContent).toContain('Older version (read-only)');
      } else if (missing && !dirty) {
        expect(container.textContent).toContain('Atom not found');
        expect(container.querySelector('textarea')).toBeNull();
      } else {
        expect(container.querySelector('textarea')).toBe(textarea);
        expect(textarea.value).toBe(dirty ? 'Unsaved fictional draft' : 'original memory');
        expect(textarea.readOnly).toBe(missing);
        if (missing) expect(container.textContent).toContain('no current version is available');
      }
      expect(errors).toHaveBeenCalledTimes(missing ? 0 : 1);
    } finally {
      await act(async () => { root.unmount(); });
      errors.mockRestore();
    }
  });

  it.each(['refresh', 'link'])('does not retire a replacement scoped reader when an unmounted draft %s finishes', async source => {
    let finishOld!: (value: AtomWithTags) => void;
    transport.invoke
      .mockResolvedValueOnce(memory('original memory', '2026-01-01T00:00:00Z'))
      .mockImplementationOnce(() => new Promise(resolve => { finishOld = resolve; }))
      .mockResolvedValue(memory('Other fictional scope', '2026-01-03T00:00:00Z'));
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness key="old-scope" />); });
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Old fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        if (source === 'refresh') useAtomsStore.setState({ atoms: [memory('old scope changed', '2026-01-02T00:00:00Z')] });
        else [...container.querySelectorAll('button')].find(button => button.textContent === 'Detach entity')!.click();
      });
      await act(async () => { root.render(<ReaderHarness key="replacement-scope" />); });
      await act(async () => { finishOld(memory('old scope changed', '2026-01-02T00:00:00Z')); });
      expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
      expect(container.querySelector('textarea')?.value).toBe('Other fictional scope');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('sends loaded category identity and does not retry over an unseen description', async () => {
    const category = {
      ...memory('Shown', '2026-01-01T00:00:00Z'), id: 'category:c1',
      title: 'Loaded title', description: 'Loaded description', summaries_revision: 4,
    };
    useUIStore.setState({
      tabs: [{ id: 'category-tab', stack: [{ type: 'atom', atomId: category.id, tagId: null, highlightText: null, editing: false }], stackIndex: 0, ordinal: 1 }],
      activeTabId: 'category-tab', nextTabOrdinal: 2,
    });
    transport.invoke.mockImplementation((command: string) => {
      if (command === 'get_atom_by_id') {
        return Promise.resolve(transport.invoke.mock.calls.length === 1 ? category : {
          ...category, description: 'Unseen description',
        });
      }
      if (command === 'approve_category') return Promise.reject('summary_snapshot_stale');
      throw new Error(`unexpected command: ${command}`);
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    await act(async () => {
      root.render(<AtomReader atomId="category:c1" viewKey="category:c1" tabId="category-tab" active />);
      await Promise.resolve();
    });
    await act(async () => {
      [...container.querySelectorAll('button')].find(button => button.textContent === 'Approve')!.click();
    });
    const mutations = transport.invoke.mock.calls.filter(([command]) => command === 'approve_category');
    expect(mutations).toHaveLength(1);
    expect(mutations[0][1]).toMatchObject({
      displayed_summary: 'Shown', displayed_title: 'Loaded title',
      displayed_description: 'Loaded description', summaries_revision: 4,
    });
    expect(useUIStore.getState().tabs[0].retired).toBe(true);
    await act(async () => { root.unmount(); });
  });

  it.each(['memory not found', 'HTTP 404: memory not found', null, 'historical'])('keeps a dirty snapshot and handles missing current state: %s', async (missing) => {
    transport.invoke
      .mockResolvedValueOnce(memory('original memory', '2026-01-01T00:00:00Z'))
      .mockResolvedValueOnce(memory('external memory', '2026-01-02T00:00:00Z'));
    if (missing === 'historical') transport.invoke.mockResolvedValueOnce({ ...memory('retained text', '2026-01-01T00:00:00Z'), historical: true });
    else if (missing === null) transport.invoke.mockResolvedValueOnce(null);
    else transport.invoke.mockRejectedValueOnce(missing);
    useUIStore.setState({
      tabs: [{
        id: 'tab-1',
        stack: [{ type: 'atom', atomId: 'memory:m1', tagId: null, highlightText: null, editing: false }],
        stackIndex: 0,
        ordinal: 1,
      }],
      activeTabId: 'tab-1',
      nextTabOrdinal: 2,
    });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => {
      root.render(<ReaderHarness />);
      await Promise.resolve();
    });
    const textarea = container.querySelector('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'local draft');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      useAtomsStore.setState({ atoms: [memory('external memory', '2026-01-02T00:00:00Z')] });
      await Promise.resolve();
    });

    expect(useUIStore.getState().tabs[0].retired).toBe(true);
    expect(container.querySelector('textarea')?.value).toBe('local draft');
    expect(container.querySelector('textarea')?.readOnly).toBe(true);
    expect(container.textContent).toContain('read-only snapshot');
    await act(async () => {
      [...container.querySelectorAll('button')]
        .find(button => button.textContent === 'Open current version')
        ?.click();
      await Promise.resolve();
    });
    expect(useUIStore.getState().tabs).toHaveLength(1);
    expect(container.textContent).toContain('no current version is available');
    expect([...container.querySelectorAll('button')].some(button => button.textContent === 'Open current version')).toBe(false);
    await act(async () => { root.unmount(); });
  });

  it('shows a current-version network failure without losing the snapshot or retry', async () => {
    transport.invoke
      .mockResolvedValueOnce(memory('original memory', '2026-01-01T00:00:00Z'))
      .mockResolvedValueOnce(memory('external memory', '2026-01-02T00:00:00Z'))
      .mockRejectedValueOnce(new Error('Fictional network unavailable'))
      .mockResolvedValueOnce(memory('external memory', '2026-01-02T00:00:00Z'));
    useUIStore.setState({
      tabs: [{ id: 'tab-1', stack: [{ type: 'atom', atomId: 'memory:m1', tagId: null, highlightText: null, editing: false }], stackIndex: 0, ordinal: 1 }],
      activeTabId: 'tab-1', nextTabOrdinal: 2,
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<ReaderHarness />); });
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Unsaved fictional draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => { useAtomsStore.setState({ atoms: [memory('external memory', '2026-01-02T00:00:00Z')] }); });
      const openCurrent = () => [...container.querySelectorAll('button')].find(button => button.textContent === 'Open current version')!;
      await act(async () => { openCurrent().click(); });
      expect(container.textContent).toContain('Fictional network unavailable');
      expect(container.textContent).not.toContain('no current version is available');
      expect(container.querySelector('textarea')).toBe(textarea);
      expect(textarea.value).toBe('Unsaved fictional draft');
      expect(textarea.readOnly).toBe(true);
      expect(useUIStore.getState().tabs).toHaveLength(1);
      await act(async () => { openCurrent().click(); });
      expect(container.textContent).not.toContain('Fictional network unavailable');
      expect(useUIStore.getState().tabs).toHaveLength(2);
      expect(useUIStore.getState().tabs[0].retired).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('discards a slow refetch that started before a successful save (later link event=%s)', async linkEvent => {
    let finishRefresh!: (value: AtomWithTags) => void;
    transport.invoke.mockImplementation((command: string) => {
      if (command === 'get_atom_by_id' && transport.invoke.mock.calls.length === 1) {
        return Promise.resolve(memory('original memory', '2026-01-01T00:00:00Z'));
      }
      if (command === 'get_atom_by_id') {
        return new Promise(resolve => { finishRefresh = resolve; });
      }
      if (command === 'update_memory_summary') {
        return Promise.resolve(memory('saved memory', '2026-01-03T00:00:00Z'));
      }
      throw new Error(`unexpected command: ${command}`);
    });
    useUIStore.setState({
      tabs: [{
        id: 'tab-1',
        stack: [{ type: 'atom', atomId: 'memory:m1', tagId: null, highlightText: null, editing: false }],
        stackIndex: 0,
        ordinal: 1,
      }],
      activeTabId: 'tab-1',
      nextTabOrdinal: 2,
    });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => {
      root.render(<ReaderHarness />);
      await Promise.resolve();
    });
    await act(async () => {
      useAtomsStore.setState({ atoms: [memory('store signal', '2026-01-02T00:00:00Z')] });
      await Promise.resolve();
    });
    const textarea = container.querySelector('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'saved memory');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')?.click();
      await Promise.resolve();
    });
    if (linkEvent) {
      transport.invoke.mockResolvedValueOnce({ ...memory('saved memory', '2026-01-03T00:00:00Z'), entity_ids: ['entity:new'], entity_names: ['New link'] });
      await act(async () => { transport.listeners.get('atom-updated')?.({ id: 'memory:m1' }); });
    }
    await act(async () => {
      finishRefresh(memory('original memory', '2026-01-01T00:00:00Z'));
      await Promise.resolve();
    });

    expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
    expect(container.querySelector('textarea')?.value).toBe('saved memory');
    await act(async () => { root.unmount(); });
  });

  it('fetches a memory again after its reader is closed and reopened', async () => {
    transport.invoke
      .mockResolvedValueOnce(memory('old memory', '2026-01-01T00:00:00Z'))
      .mockResolvedValueOnce(memory('current memory', '2026-01-02T00:00:00Z'));
    const firstContainer = document.createElement('div');
    const firstRoot = createRoot(firstContainer);
    await act(async () => {
      firstRoot.render(<AtomReader atomId="memory:m1" viewKey="first" />);
      await Promise.resolve();
    });
    await act(async () => { firstRoot.unmount(); });

    const secondContainer = document.createElement('div');
    const secondRoot = createRoot(secondContainer);
    await act(async () => {
      secondRoot.render(<AtomReader atomId="memory:m1" viewKey="second" />);
      await Promise.resolve();
    });

    expect(transport.invoke).toHaveBeenCalledTimes(2);
    expect(secondContainer.querySelector('textarea')?.value).toBe('current memory');
    await act(async () => { secondRoot.unmount(); });
  });
});

describe.each(['memory', 'category'])('AtomReader %s link draft protection', kind => {
  const originalValue = (): AtomWithTags => ({
    ...memory('Original prose', '2026-01-01T00:00:00Z'),
    id: kind === 'memory' ? 'memory:m1' : 'category:c1',
    entity_ids: ['entity:old'], entity_names: ['Old link'],
    summaries_revision: 1, description: '', category_kind: 'topic',
    members: [{
      id: 'memory:member', memory_id: 'member', memory_ref: 'M1', summary: 'Fictional member',
      memory_type: 'event', happened_at: null, created_at: null, status: 'Active', cited: false,
    }],
  });
  const mount = async (id: string) => {
    useUIStore.setState({ tabs: [{ id: 'tab-1', stack: [], stackIndex: 0, ordinal: 1 }], activeTabId: 'tab-1' });
    const container = document.createElement('div');
    const root = createRoot(container);
    await act(async () => { root.render(<ReaderHarness atomId={id} initialEditing />); });
    return { container, root };
  };
  const edit = async (container: HTMLDivElement) => {
    const textarea = [...container.querySelectorAll('textarea')].find(input => input.value === 'Original prose')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Fictional draft');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    return textarea;
  };

  if (kind === 'memory') it.each([false, true])('refreshes a merge without disturbing an open wording draft (speaker only: %s)', async speakerOnly => {
    const original = { ...originalValue(), ...(speakerOnly ? { entity_ids: [], entity_names: [], speaker_id: 'entity:old' } : {}) };
    transport.invoke.mockResolvedValueOnce(original)
      .mockResolvedValueOnce(speakerOnly ? { ...original, speaker_id: 'entity:keeper' }
        : { ...original, entity_ids: ['entity:keeper'], entity_names: ['Keeper link'] });
    const { container, root } = await mount(original.id);
    try {
      const textarea = await edit(container);
      await act(async () => {
        transport.listeners.get('memu-entity-merged')?.({ keep_id: 'other', duplicate_id: 'unrelated' });
      });
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => {
        transport.listeners.get('memu-entity-merged')?.({ keep_id: 'keeper', duplicate_id: 'old' });
      });
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      if (!speakerOnly) expect(container.querySelector('[data-entity-links]')?.textContent).toBe('Keeper link');
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(false);
      expect(container.querySelector('[data-picker-active="true"]')).not.toBeNull();
      await act(async () => useUIStore.getState().retireTab('tab-1'));
      expect(container.querySelector('[data-picker-active="false"]')).not.toBeNull();
      await act(async () => {
        transport.listeners.get('memu-entity-merged')?.({ keep_id: 'keeper', duplicate_id: 'another' });
      });
      expect(transport.invoke).toHaveBeenCalledTimes(2);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  if (kind === 'category') it('shows a chat filing without overwriting the open dossier draft', async () => {
    const updated = originalValue();
    transport.invoke.mockResolvedValueOnce({ ...updated, members: [] })
      .mockResolvedValueOnce({ ...updated, summaries_revision: 2 });
    const { container, root } = await mount(updated.id);
    try {
      const textarea = await edit(container);
      await act(async () => {
        transport.listeners.get('memu-reviews-changed')?.({ category_id: updated.id, summaries_revision: 2 });
      });
      expect(container.textContent).toContain('Memories in this dossier (1)');
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(false);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each(['settled', 'before-effects', 'direct-response'])('preserves a draft when external prose arrives %s', async order => {
    const original = originalValue();
    const linked = { ...original, entity_ids: [], entity_names: [], members: [] };
    let finishLink!: (value: AtomWithTags) => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise(resolve => { finishLink = resolve; }))
      .mockResolvedValue({ ...linked, content: 'External prose' });
    const { container, root } = await mount(original.id);
    try {
      const textarea = await edit(container);
      if (kind === 'category') await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent?.startsWith('Memories in this dossier'))!.click();
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === (kind === 'memory' ? 'Detach entity' : 'Detach'))!.click();
      });
      const refresh = () => transport.listeners.get('tagging-complete')?.({ atom_id: original.id });
      if (order === 'before-effects') {
        await act(async () => {
          finishLink(linked);
          await Promise.resolve();
          // Complete the refresh before React restores the dirty ref through its effect.
          refresh();
          await Promise.resolve();
        });
      } else {
        await act(async () => { finishLink(order === 'direct-response' ? { ...linked, content: 'External prose' } : linked); });
        if (order === 'settled') {
          expect(textarea.value).toBe('Fictional draft');
          expect(useUIStore.getState().tabs[0].retired).not.toBe(true);
          if (kind === 'memory') expect(container.querySelector('[data-entity-links]')?.textContent).toBe('');
          else expect(container.textContent).toContain('Memories in this dossier (0)');
          await act(async () => { refresh(); });
        }
      }
      expect(container.querySelectorAll('textarea')).toContain(textarea);
      expect(textarea.value).toBe('Fictional draft');
      expect(textarea.readOnly).toBe(true);
      expect(useUIStore.getState().tabs[0].retired).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([
    ['Save', 'success'], ['Save', 'failure'], ['Approve', 'success'], ['Approve', 'failure'],
  ])('handles a queued external refresh after %s %s', async (action, outcome) => {
    const original = originalValue();
    if (action === 'Save') Object.assign(original, {
      approved_at: original.updated_at, approved_summary: original.content, approved_description: '',
    });
    let finish!: (value: AtomWithTags) => void;
    let fail!: (error: Error) => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise((resolve, reject) => { finish = resolve; fail = reject; }))
      .mockResolvedValue({ ...original, content: 'External prose' });
    const { container, root } = await mount(original.id);
    try {
      const textarea = action === 'Save' ? await edit(container) : null;
      await act(async () => { [...container.querySelectorAll('button')].find(button => button.textContent === action)!.click(); });
      await act(async () => { transport.listeners.get('tagging-complete')?.({ atom_id: original.id }); });
      await act(async () => {
        if (outcome === 'failure') fail(new Error('Fictional mutation failure'));
        else finish({ ...original, content: action === 'Save' ? 'Fictional draft' : original.content });
      });
      const keepDraft = action === 'Save' && outcome === 'failure';
      expect(Boolean(useUIStore.getState().tabs[0].retired)).toBe(keepDraft);
      if (keepDraft) {
        expect(textarea!.value).toBe('Fictional draft');
        expect(textarea!.readOnly).toBe(true);
      } else {
        expect(container.textContent).not.toContain('read-only snapshot');
        expect([...container.querySelectorAll('textarea')].some(input => input.value === 'External prose')
          || container.textContent?.includes('External prose')).toBe(true);
      }
    } finally {
      await act(async () => { root.unmount(); });
    }
  });
});

describe('AtomReader related record changes', () => {
  const original = memory('Original prose', '2026-01-01T00:00:00Z');
  const dossier = {
    ...original, id: 'category:c1', content: 'Original prose [M2]',
    citations: [{ ref: '[M2]', memory_id: 'm2', summary: 'Old excerpt' }],
  };
  const emit = (event: string, payload: unknown) => transport.listeners.get(event)?.(payload);

  it('opens a related memory and updates its preview on scoped link changes and edits', async () => {
    const start = { ...original, memory_ref: 1 };
    const link = { id: 'memory:m2', memory_ref: 2, summary: 'A bloom', relation: 'evolved_into', outgoing: true };
    const change = { user_id: 'Fictional User', soul_id: 'Fictional Soul', from: 1, to: 2 };
    transport.invoke.mockResolvedValueOnce(start).mockResolvedValueOnce({ ...start, related_memories: [link] })
      .mockResolvedValueOnce({ ...start, related_memories: [{ ...link, summary: 'A red bloom' }] });
    const openReader = vi.spyOn(useUIStore.getState(), 'openReader').mockImplementation(() => undefined);
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => root.render(<AtomReader atomId={start.id} viewKey="memory" />));
      expect(container.textContent).toContain('Similar memories');
      expect(container.textContent).not.toContain('Related');
      await act(async () => emit('memu-memory-link-changed', { ...change, soul_id: 'Another' }));
      await act(async () => emit('memu-memory-link-changed', { ...change, from: 3 }));
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => emit('memu-memory-link-changed', change));
      const button = container.querySelector<HTMLButtonElement>('[title="A bloom"]')!;
      expect(button.textContent).toBe('Evolved into → M2');
      button.click();
      expect(openReader).toHaveBeenCalledWith(link.id, undefined, { newTab: false, background: false });
      await act(async () => emit('atom-updated', { id: link.id }));
      expect(button.title).toBe('A red bloom');
    } finally {
      openReader.mockRestore();
      await act(async () => root.unmount());
    }
  });

  it('coalesces hidden citation and deletion invalidations into one detail read on activation', async () => {
    transport.invoke.mockResolvedValueOnce(dossier).mockResolvedValueOnce({ ...dossier, citations: [] });
    const container = document.createElement('div');
    const root = createRoot(container);
    const render = (active: boolean) => root.render(<AtomReader atomId={dossier.id} viewKey="dossier" active={active} />);
    try {
      await act(async () => render(true));
      expect(container.querySelector('[title="Old excerpt"]')).not.toBeNull();
      await act(async () => render(false));
      await act(async () => {
        emit('atom-updated', { id: 'memory:m2' });
        emit('memu-memory-deleted', { id: 'memory:root' });
      });
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => render(true));
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      expect(container.querySelector('[title="Old excerpt"]')).toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('refreshes a dossier for edits to cited memories, not unrelated memories', async () => {
    transport.invoke.mockResolvedValueOnce(dossier)
      .mockResolvedValueOnce({ ...dossier, citations: [{ ...dossier.citations[0], summary: 'New excerpt' }] });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => root.render(<AtomReader atomId={dossier.id} viewKey="dossier" />));
      await act(async () => emit('atom-updated', { id: 'memory:unrelated' }));
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => emit('atom-updated', { id: 'memory:m2' }));
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      expect(container.querySelector('[title="New excerpt"]')).not.toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('targets membership refreshes and rechecks first and last citation badges', async () => {
    const cited = { ...original, dossier_usages: [{ id: 'category:c1', name: 'Fictional dossier', cited: true, ref: 'M1' }] };
    transport.invoke.mockResolvedValueOnce(original).mockResolvedValueOnce(cited).mockResolvedValueOnce(original)
      .mockResolvedValueOnce({ ...original, dossier_usages: [{ ...cited.dossier_usages[0], cited: false, ref: null }] });
    const container = document.createElement('div');
    const root = createRoot(container);
    const isDeleteDisabled = () => [...container.querySelectorAll('button')].find(button => button.textContent === 'Delete')?.disabled;
    try {
      await act(async () => root.render(<AtomReader atomId={original.id} viewKey="memory" />));
      await act(async () => emit('memu-reviews-changed', { category_id: dossier.id, memory_id: 'memory:m2' }));
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => emit('memu-reviews-changed', { category_id: dossier.id }));
      expect(isDeleteDisabled()).toBe(true);
      await act(async () => emit('memu-reviews-changed', { category_id: dossier.id }));
      expect(isDeleteDisabled()).toBe(false);
      await act(async () => emit('memu-reviews-changed', { category_id: dossier.id, memory_id: original.id }));
      expect(container.textContent).toContain('Fictional dossier');
      expect(transport.invoke).toHaveBeenCalledTimes(4);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('applies the complete dossier event over an in-flight detail read', async () => {
    let finishRead!: (value: AtomWithTags) => void;
    transport.invoke.mockImplementationOnce(() => new Promise(resolve => { finishRead = resolve; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => root.render(<AtomReader atomId={dossier.id} viewKey="dossier" initialEditing />));
      await act(async () => emit('memu-reviews-changed', {
        category_id: dossier.id, summaries_revision: 2,
        category: { id: dossier.id, label: 'Fictional dossier', summary: 'New prose', created_at: dossier.created_at, updated_at: dossier.updated_at, members: [], citations: [] },
      }));
      await act(async () => finishRead(dossier));
      expect([...container.querySelectorAll('textarea')].map(input => input.value)).toContain('New prose');
      expect(transport.invoke).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it.each(['single reader', 'prior draft', 'already navigated'])('deletes locally without closing another view (%s)', async scenario => {
    const entry = { type: 'atom' as const, atomId: original.id, tagId: null, highlightText: null, editing: false };
    const priorDraft = { ...entry, atomId: dossier.id, editing: true };
    const tabs = ['tab-1', 'other-draft'].map((id, index) => ({ id, ordinal: index + 1, stack: [entry], stackIndex: 0 }));
    if (scenario === 'prior draft') tabs[0] = { ...tabs[0], stack: [priorDraft, entry], stackIndex: 1 };
    useUIStore.setState({ tabs, activeTabId: 'tab-1' });
    useAtomsStore.setState({ atoms: [original] });
    let finishDelete!: () => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise<void>(resolve => { finishDelete = resolve; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => root.render(<ReaderHarness />));
      await act(async () => [...container.querySelectorAll('button')].find(button => button.textContent === 'Delete')!.click());
      await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[data-modal] button')].find(button => button.textContent === 'Delete')!.click());
      if (scenario === 'already navigated') await act(async () => {
        useUIStore.setState({ tabs: [{ ...tabs[0], stack: [entry, priorDraft], stackIndex: 1 }, tabs[1]] });
      });
      await act(async () => finishDelete());
      const remaining = useUIStore.getState().tabs;
      expect(remaining.map(tab => tab.id)).toEqual(scenario === 'single reader' ? ['other-draft'] : ['tab-1', 'other-draft']);
      if (scenario !== 'single reader') expect(remaining[0].stack[remaining[0].stackIndex]).toBe(priorDraft);
      expect(useAtomsStore.getState().atoms).toEqual([original]);
      expect(transport.invoke.mock.calls.map(([command]) => command)).toEqual(['get_atom_by_id', 'delete_memory']);
    } finally {
      await act(async () => root.unmount());
    }
  });
});
