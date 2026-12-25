import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const transport = vi.hoisted(() => ({
  invoke: vi.fn(),
  listeners: new Map<string, (payload: unknown) => void>(),
  subscribe: vi.fn((event: string, callback: (payload: unknown) => void) => {
    transport.listeners.set(event, callback);
    return () => transport.listeners.delete(event);
  }),
}));

vi.mock('../../lib/transport', () => ({ getTransport: () => transport }));

import { PendingReviewPanel } from './PendingReviewPanel';
import { normalizeServerEvent } from '../../lib/transport/event-normalizer';

afterEach(() => {
  transport.invoke.mockReset();
  transport.listeners.clear();
});

describe('PendingReviewPanel', () => {
  it('refreshes incoming and symmetric links without replacing a draft', async () => {
    sessionStorage.setItem('openalma.user', 'TestOwner');
    sessionStorage.setItem('openalma.soul', 'TestSoul');
    const item = { id: 'memory:b', memory_ref: 2, memory_type: 'knowledge', summary: 'A sprout' };
    const link = { id: 'memory:a', memory_ref: 1, summary: 'A seed', outgoing: false };
    const snapshot = { items: [item], categories: [], soul_summaries: [], summaries_revision: 0 };
    transport.invoke.mockResolvedValueOnce(snapshot).mockResolvedValueOnce({ ...snapshot, items: [{ ...item,
      related_memories: [{ ...link, relation: 'causes' }, { ...link, relation: 'parallels' }],
    }] });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => root.render(<PendingReviewPanel />));
      const draft = container.querySelector<HTMLTextAreaElement>('[aria-label="Memory summary"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Unsaved');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => transport.listeners.get('memu-memory-link-changed')?.({
        user_id: 'TestOwner', soul_id: 'TestSoul', from: 1, to: 2,
      }));
      expect(container.textContent).toContain('Caused by ← M1');
      expect(container.textContent).toContain('Parallels ↔ M1');
      await act(async () => transport.listeners.get('atom-updated')?.({
        id: link.id, content: 'New seed', approved_at: '2026-01-01',
      }));
      expect(container.querySelectorAll('[title="New seed"]')).toHaveLength(2);
      await act(async () => transport.listeners.get('memu-memory-deleted')?.({ id: link.id }));
      expect(container.textContent).not.toContain('Related');
      expect(draft.value).toBe('Unsaved');
      expect(draft.readOnly).toBe(false);
    } finally {
      await act(async () => root.unmount());
      sessionStorage.clear();
    }
  });

  it.each(['dirty', 'late', 'late while dirty'] as const)('keeps current wording after a mention notification (%s)', async scenario => {
    const id = 'memory:atlas';
    const original = { id, summary: 'Old atlas wording', memory_type: 'knowledge', updated_at: '2026-12-08T10:00:00+00:00' };
    const onStale = vi.fn();
    transport.invoke.mockResolvedValue({
      items: [original],
      categories: [{ id: 'category:atlas', label: 'Atlas', summary: 'See [M27]',
        citations: [{ ref: '[M27]', memory_id: 'atlas', summary: original.summary }] }],
      soul_summaries: [], summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    const publish = (atom: object) => {
      const event = normalizeServerEvent({ type: 'MemuMemoryEdited', atom })!;
      transport.listeners.get(event.event)?.(event.payload);
    };
    const atom = { id, content: original.summary, updated_at: original.updated_at, approved_at: null,
      source: 'knowledge', tags: [] };
    const revised = 'New atlas wording';
    try {
      await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
      if (scenario !== 'dirty') {
        await act(async () => publish({ ...atom, content: revised, previous_summary: original.summary,
          updated_at: '2026-12-08T10:00:01+00:00' }));
      }
      const draft = container.querySelector<HTMLTextAreaElement>('[aria-label="After"], [aria-label="Memory summary"]')!;
      if (scenario !== 'late') {
        await act(async () => {
          Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Unsaved atlas draft');
          draft.dispatchEvent(new Event('input', { bubbles: true }));
        });
      }
      await act(async () => publish({ ...atom, mentions_only: true, entity_ids: ['entity:observatory'] }));
      expect(draft.value).toBe(scenario === 'late' ? revised : 'Unsaved atlas draft');
      expect(draft.readOnly).toBe(false);
      expect(onStale).not.toHaveBeenCalled();
      expect([...container.querySelectorAll('button')].find(button => button.textContent === 'M27')?.title)
        .toBe(scenario === 'dirty' ? original.summary : revised);
      expect(transport.invoke).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it.each(['during', 'after'])('ignores a mention on a cited, approved memory %s the reviews read', async delivery => {
    const snapshot = { items: [], soul_summaries: [], summaries_revision: 1,
      categories: [{ id: 'category:atlas', label: 'Atlas', summary: 'See [M27]',
        citations: [{ ref: '[M27]', memory_id: 'atlas', summary: 'Current atlas excerpt' }] }] };
    let finish!: (value: typeof snapshot) => void;
    transport.invoke.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValue(snapshot);
    const container = document.createElement('div');
    const root = createRoot(container);
    const mention = normalizeServerEvent({ type: 'MemuMemoryEdited', atom: {
      id: 'memory:atlas', content: 'Older atlas excerpt', approved_at: '2026-12-08T10:00:00+00:00',
      mentions_only: true,
    } })!;
    const publish = () => transport.listeners.get(mention.event)?.(mention.payload);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      await act(async () => {
        if (delivery === 'during') publish();
        finish(snapshot);
      });
      if (delivery === 'after') await act(async () => publish());
      expect([...container.querySelectorAll('button')].find(button => button.textContent === 'M27')?.title)
        .toBe('Current atlas excerpt');
      expect(transport.invoke).toHaveBeenCalledExactlyOnceWith('list_pending_memu_reviews');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('adds only scoped pending creations, once and with no Before text', async () => {
    sessionStorage.setItem('openalma.user', 'TestOwner');
    sessionStorage.setItem('openalma.soul', 'TestSoul');
    const atom = { id: 'memory:kite', approved_at: null, content: 'A kite crossed the observatory.',
      source: 'episode', tags: [], memory_ref: 42 };
    transport.invoke.mockImplementation((command: string) => Promise.resolve(command === 'get_atom' ? atom : {
      items: [{ id: 'memory:existing', summary: 'Existing sketch', memory_type: 'knowledge' }],
      categories: [], soul_summaries: [], summaries_revision: 1,
    }));
    const container = document.createElement('div');
    const root = createRoot(container);
    const publish = (id: string, approved_at: string | null, soul_id = 'TestSoul') => {
      const event = normalizeServerEvent({
        type: 'MemuMemoryCreated', user_id: 'TestOwner', soul_id,
        atom: { ...atom, id, approved_at },
      });
      if (event) transport.listeners.get(event.event)?.(event.payload);
    };
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const draft = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Unfinished sketch');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
        publish('memory:approved', '2026-12-08T10:00:00Z');
        publish('memory:other', null, 'OtherSoul');
        publish('memory:kite', null);
        publish('memory:kite', null);
      });
      expect([...container.querySelectorAll('textarea')].map(row => row.value))
        .toEqual(['Unfinished sketch', 'A kite crossed the observatory.']);
      expect(container.textContent).toContain('episode');
      expect(container.querySelector('[aria-label="Before last edit"]')).toBeNull();
      expect(transport.invoke).toHaveBeenCalledWith('get_atom', { id: atom.id }, { workspace: false });
      expect(transport.invoke.mock.calls.filter(([command]) => command === 'list_pending_memu_reviews')).toHaveLength(1);
    } finally {
      await act(async () => { root.unmount(); });
      sessionStorage.clear();
    }
  });

  it('applies out-of-order revisions to distinct dossiers without retiring on unchanged editable fields', async () => {
    const first = { id: 'category:c1', label: 'First', summary: 'First proposal', members: [], citations: [] };
    const second = { ...first, id: 'category:c2', label: 'Second', summary: 'Second proposal' };
    transport.invoke.mockResolvedValue({ items: [], categories: [first, second], soul_summaries: [], summaries_revision: 1 });
    const onStale = vi.fn();
    const container = document.createElement('div');
    const root = createRoot(container);
    const publish = (category: typeof first, summaries_revision: number, pending = true) =>
      transport.listeners.get('memu-reviews-changed')?.({ category_id: category.id, summaries_revision, pending, category });
    try {
      await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
      const title = container.querySelector('input')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(title, 'Local title');
        title.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        publish({ ...second, summary: 'Latest second' }, 4);
        publish(first, 3);
        publish({ ...second, summary: 'Older second' }, 2);
      });
      expect(onStale).not.toHaveBeenCalled();
      expect([...container.querySelectorAll('input')].map(input => input.value)).toEqual(['Local title', 'Second']);
      expect(container.querySelectorAll<HTMLTextAreaElement>('[aria-label="Proposed summary"]')[1].value).toBe('Latest second');
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Approve')!.click();
      });
      expect(transport.invoke).toHaveBeenLastCalledWith('approve_category', expect.objectContaining({ summaries_revision: 4 }));
      await act(async () => { publish(first, 5, false); });
      expect(onStale).toHaveBeenCalledOnce();
      expect(title.value).toBe('Local title');
      expect(container.contains(title)).toBe(true);
      expect(title.readOnly).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('keeps a dossier draft when external approval races a failed save', async () => {
    const category = { id: 'category:observatory', summary: 'Moon atlas', members: [], citations: [] };
    let rejectSave!: (error: string) => void;
    transport.invoke.mockResolvedValueOnce({ items: [], categories: [category], soul_summaries: [], summaries_revision: 1 })
      .mockImplementationOnce(() => new Promise((_, reject) => { rejectSave = reject; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const draft = container.querySelector<HTMLTextAreaElement>('[aria-label="Proposed summary"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Local star atlas');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')!.click();
      });
      await act(async () => {
        transport.listeners.get('memu-reviews-changed')?.({
          category_id: category.id, summaries_revision: 2, pending: false, category,
        });
        rejectSave('summary_snapshot_stale');
      });
      expect(container.contains(draft)).toBe(true);
      expect(draft.value).toBe('Local star atlas');
      expect(draft.readOnly).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('re-reads a legacy Rust dossier event without dereferencing missing detail', async () => {
    const memory = { id: 'memory:m1', summary: 'Pending memory', memory_type: 'knowledge' };
    const initial = { items: [memory], categories: [], soul_summaries: [], summaries_revision: 1 };
    transport.invoke.mockResolvedValueOnce(initial).mockResolvedValueOnce({
      ...initial, summaries_revision: 2,
      categories: [{ id: 'category:c1', label: 'Loaded from review list', summary: 'Proposal' }],
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const draft = container.querySelector('textarea')!;
      const edit = (summary: string) => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, summary);
        draft.dispatchEvent(new Event('input', { bubbles: true }));
      };
      await act(async () => { edit('Local draft'); });
      await act(async () => {
        const event = normalizeServerEvent({
          type: 'MemuReviewsChanged', category_id: 'category:c1', summaries_revision: 2, pending: true,
        })!;
        transport.listeners.get(event.event)?.(event.payload);
      });
      expect(draft.value).toBe('Local draft');
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await act(async () => { edit(memory.summary); });
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      expect(container.querySelector<HTMLInputElement>('input:not([type="date"])')?.value).toBe('Loaded from review list');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });
  it('patches dossier comparisons and citation badges without resetting filing or unrelated drafts', async () => {
    const category = {
      id: 'category:c1', label: 'Field notes', summary: 'Proposed', approved_summary: 'Approved',
      members: [], citations: [],
    };
    transport.invoke.mockResolvedValue({
      items: [{ id: 'memory:m1', memory_ref: 42, summary: 'Evidence', memory_type: 'knowledge' }],
      categories: [category], soul_summaries: [], summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    const publish = (detail: object, revision: number, membership = false) => act(async () => {
      transport.listeners.get('memu-reviews-changed')?.({
        category_id: category.id, category: detail, summaries_revision: revision, pending: true,
        ...(membership ? { memory_id: 'memory:m1' } : {}),
      });
    });
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const memory = container.querySelector('textarea')!;
      const draft = container.querySelector<HTMLTextAreaElement>('[aria-label="Proposed summary"]')!;
      const edit = (field: HTMLTextAreaElement, value: string) => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(field, value);
        field.dispatchEvent(new Event('input', { bubbles: true }));
      };
      await act(async () => { edit(memory, 'Local memory'); edit(draft, 'Local dossier'); });
      const filed = { ...category, members: [{ id: 'memory:m1', memory_ref: '[M42]' }] };
      await publish(filed, 2, true);
      expect(container.textContent).toContain('Used by');
      expect(draft.value).toBe('Local dossier');
      expect(draft.readOnly).toBe(false);
      await publish(category, 3, true);
      await publish(filed, 2, true); // Delayed attach must not undo the later detach.
      expect(container.textContent).not.toContain('Used by');
      await act(async () => { edit(draft, 'Proposed'); });
      const citation = { ref: '[M42]', memory_id: 'm1', summary: 'Evidence' };
      await publish({ ...category, summary: 'Cites [M42]', approved_summary: 'Last approved', citations: [citation] }, 4);
      expect(draft.value).toBe('Cites [M42]');
      expect(container.querySelector<HTMLTextAreaElement>('[aria-label="Approved summary"]')?.value).toBe('Last approved');
      const button = [...memory.closest('article')!.querySelectorAll('button')].find(button => button.textContent === 'Delete')!;
      expect(button.disabled).toBe(true);
      await publish(category, 5);
      expect(button.disabled).toBe(false);
      expect(memory.value).toBe('Local memory');
      expect(transport.invoke).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('coalesces hidden deletion reads and adds receipts without dropping a surviving draft', async () => {
    const items = ['m1', 'm2', 'm3'].map(id => ({ id: `memory:${id}`, summary: id, memory_type: 'knowledge' }));
    const initial = { items, categories: [], soul_summaries: [], summaries_revision: 1 };
    transport.invoke.mockResolvedValueOnce(initial).mockResolvedValueOnce({
      ...initial, items: [items[0]], recent_removals: [{ memory_id: 'm3', memory_ref: 42 }],
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const draft = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Local draft');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
        root.render(<PendingReviewPanel active={false} />);
      });
      await act(async () => {
        for (const id of ['memory:m2', 'memory:m3']) {
          transport.listeners.get('memu-memory-deleted')?.({ id, by_agent: true });
        }
      });
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      expect(container.querySelectorAll('textarea')).toHaveLength(1);
      await act(async () => { root.render(<PendingReviewPanel />); });
      expect(transport.invoke).toHaveBeenCalledTimes(2);
      expect(container.querySelector('details')?.textContent).toContain('[M42]');
      expect(draft.value).toBe('Local draft');
      expect(draft.readOnly).toBe(false);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });
  it('requeues a removals read invalidated twice without replacing a draft', async () => {
    const items = ['draft', 'comet', 'moon', 'star'].map(id => ({ id: `memory:${id}`, summary: id, memory_type: 'knowledge' }));
    const initial = { items, categories: [], soul_summaries: [], summaries_revision: 1 };
    let resolveRead!: (value: typeof initial) => void;
    const obsoleteRead = () => new Promise<typeof initial>(resolve => { resolveRead = resolve; });
    transport.invoke.mockResolvedValueOnce(initial)
      .mockImplementationOnce(obsoleteRead).mockImplementationOnce(obsoleteRead)
      .mockResolvedValueOnce({ ...initial, items: [items[0]], recent_removals: [{ memory_id: 'star', memory_ref: 43 }] });
    const container = document.createElement('div');
    const root = createRoot(container);
    const remove = (id: string) => transport.listeners.get('memu-memory-deleted')?.({ id, by_agent: true });
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const draft = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Fictional draft');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
        remove(items[1].id);
      });
      for (const item of items.slice(2)) {
        await act(async () => { remove(item.id); resolveRead(initial); });
      }
      expect(container.textContent).not.toContain('Reviews changed while loading');
      expect(container.querySelector('details')?.textContent).toContain('[M43]');
      expect(container.querySelectorAll('textarea')).toHaveLength(1);
      expect(draft.value).toBe('Fictional draft');
      expect(draft.readOnly).toBe(false);
      expect(container.querySelector('details summary')?.textContent).toContain('latest 100');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('shows the latest agent edit and lists removals without a restore action', async () => {
    transport.invoke.mockResolvedValue({
      items: [{ id: 'memory:m1', summary: 'Kept fact', previous_summary: 'Old wording' }],
      categories: [{ id: 'category:c1', label: 'Field notes', summary: 'Cites [M41]', previous_summary: 'Cited [M42]' }],
      soul_summaries: [], summaries_revision: 1,
      recent_removals: [{ memory_id: 'm2', memory_ref: 42 }],
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const [before, after] = container.querySelectorAll('textarea');
      expect(before.value).toBe('Old wording');
      expect(before.readOnly).toBe(true);
      expect(after.value).toBe('Kept fact');
      expect(after.readOnly).toBe(false);
      for (const [field, height] of [[before, 320], [after, 400]] as const) {
        expect(field.closest('label')?.classList.contains('lg:contents')).toBe(true);
        Object.defineProperty(field, 'scrollHeight', { configurable: true, value: height });
        await act(async () => { field.dispatchEvent(new FocusEvent('focusin', { bubbles: true })); });
        expect(field.style.height).toBe(`${height}px`);
      }
      Object.defineProperty(after, 'scrollHeight', { value: 480 });
      await act(async () => { after.dispatchEvent(new Event('input', { bubbles: true })); });
      expect(after.style.height).toBe('480px');
      const approve = after.closest('article')!.querySelector('button');
      await act(async () => { after.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: approve })); });
      expect(before.style.height).toBe('320px');
      expect(after.style.height).toBe('480px');
      await act(async () => { after.dispatchEvent(new FocusEvent('focusout', { bubbles: true })); });
      expect(before.style.height).toBe('');
      expect(after.style.height).toBe('');
      expect(container.querySelector('details')?.textContent).toContain('[M42]');
      expect(container.querySelector('details button')).toBeNull();
      expect(container.querySelector<HTMLTextAreaElement>('[aria-label="Previous summary"]')?.value).toBe('Cited [M42]');
      expect(container.querySelector<HTMLTextAreaElement>('[aria-label="Proposed summary"]')?.value).toBe('Cites [M41]');
      expect(container.querySelector('[aria-label="Proposed summary"]')?.classList.contains('min-h-[130px]')).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('locks memory fields while Refresh is pending', async () => {
    const original = { items: [{ id: 'memory:m1', summary: 'Original fictional prose' }],
      categories: [], soul_summaries: [], summaries_revision: 1 };
    let finish!: (value: unknown) => void;
    transport.invoke.mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const textarea = container.querySelector('textarea')!;
      expect(textarea.readOnly).toBe(false);
      await act(async () => { [...container.querySelectorAll('button')].find(button => button.textContent === 'Refresh')!.click(); });
      expect(textarea.readOnly).toBe(true);
      await act(async () => { finish({ ...original, items: [{ id: 'memory:m1', summary: 'Fresh fictional prose' }] }); });
      expect(textarea.readOnly).toBe(false);
      expect(textarea.value).toBe('Fresh fictional prose');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('approves with loaded category identity rather than draft fields', async () => {
    transport.invoke.mockResolvedValueOnce({
      items: [], categories: [{ id: 'category:c1', label: 'Loaded title', description: 'Loaded brief', summary: 'Shown' }],
      soul_summaries: [], summaries_revision: 4,
    }).mockRejectedValueOnce('summary_snapshot_stale');
    const container = document.createElement('div');
    const mounted = createRoot(container);
    await act(async () => { mounted.render(<PendingReviewPanel />); });
    const input = container.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(input, 'Draft title');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')!.click();
    });
    expect(transport.invoke).toHaveBeenLastCalledWith('update_category_summary', expect.objectContaining({
      title: 'Draft title', displayed_title: 'Loaded title', displayed_description: 'Loaded brief',
      displayed_summary: 'Shown', summaries_revision: 4,
    }));
    await act(async () => { mounted.unmount(); });
  });

  it('does not let an in-flight reload overwrite a newer review event', async () => {
    let finishLoad!: (value: unknown) => void;
    transport.invoke
      .mockImplementationOnce(() => new Promise(resolve => { finishLoad = resolve; }))
      .mockResolvedValueOnce({
        items: [],
        categories: [{ id: 'category:c2', label: 'Fresh category', summary: 'new' }],
        soul_summaries: [],
        summaries_revision: 2,
      });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel />); });
    await act(async () => {
      transport.listeners.get('memu-reviews-changed')?.({
        category_id: 'category:c1',
        category: { id: 'category:c1', summary: 'Approved now', members: [], citations: [] },
        summaries_revision: 2,
        pending: false,
      });
      finishLoad({
        items: [],
        categories: [{ id: 'category:c1', label: 'Stale category', summary: 'old' }],
        soul_summaries: [],
        summaries_revision: 2,
      });
    });

    expect(transport.invoke).toHaveBeenCalledTimes(2);
    expect(container.querySelector('input')?.value).toBe('Fresh category');
    await act(async () => { root.unmount(); });
  });

  it('applies a Soul-summary event after a higher dossier revision', async () => {
    transport.invoke.mockResolvedValue({
      items: [],
      categories: [],
      soul_summaries: [{ id: 'soul-summary:narrative_self', kind: 'narrative_self', summary: 'old' }],
      summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel />); });
    await act(async () => {
      transport.listeners.get('memu-reviews-changed')?.({
        category_id: 'category:observatory', summaries_revision: 4, pending: true,
        category: { id: 'category:observatory', summary: 'Moon atlas', members: [], citations: [] },
      });
      transport.listeners.get('memu-soul-summary-changed')?.({
        id: 'soul-summary:narrative_self',
        kind: 'narrative_self',
        summary: 'new soul summary',
        summaries_revision: 2,
      });
    });

    expect(container.textContent).toContain('new soul summary');
    await act(async () => {
      transport.listeners.get('memu-soul-summary-changed')?.({
        id: 'soul-summary:narrative_self',
        kind: 'narrative_self',
        summary: 'new soul summary',
        pending: false,
        summaries_revision: 3,
      });
    });
    expect(container.textContent).not.toContain('new soul summary');
    await act(async () => { root.unmount(); });
  });

  it('sizes both dossier bodies to the taller text until explicitly collapsed', async () => {
    transport.invoke.mockResolvedValue({
      items: [], categories: [{ id: 'category:atlas', approved_summary: 'Old', summary: 'Draft' }],
      soul_summaries: [], summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const before = container.querySelector<HTMLTextAreaElement>('[aria-label="Approved summary"]')!;
      const after = container.querySelector<HTMLTextAreaElement>('[aria-label="Proposed summary"]')!;
      Object.defineProperty(before, 'scrollHeight', { value: 400 });
      Object.defineProperty(after, 'scrollHeight', { get: () => after.value.length * 50 });
      const heights = () => [before.style.height, after.style.height];
      await act(async () => { before.dispatchEvent(new FocusEvent('focusin', { bubbles: true })); });
      expect(heights()).toEqual(['', '']);
      const toggle = container.querySelector<HTMLButtonElement>('[aria-label="Expand dossier"]')!;
      await act(async () => { toggle.click(); });
      expect(heights()).toEqual(['400px', '400px']);
      expect(toggle.getAttribute('aria-expanded')).toBe('true');
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(after, 'Longer draft');
        after.dispatchEvent(new Event('input', { bubbles: true }));
        after.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
      });
      expect(heights()).toEqual(['600px', '600px']);
      expect(toggle.getAttribute('aria-label')).toBe('Collapse dossier');
      await act(async () => { toggle.click(); });
      expect(heights()).toEqual(['', '']);
      expect(after.value).toBe('Longer draft');
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('removes narrative self after Save + approve and uses matching text geometry', async () => {
    transport.invoke
      .mockResolvedValueOnce({
        items: [],
        categories: [],
        soul_summaries: [{
          id: 'soul-summary:narrative_self',
          kind: 'narrative_self',
          label: 'Narrative Self',
          approved_summary: 'Same shaped paragraph.',
          summary: 'Same shaped paragraph.',
        }],
        summaries_revision: 1,
      })
      .mockResolvedValueOnce({
        id: 'soul-summary:narrative_self',
        kind: 'narrative_self',
        summary: 'Edited paragraph.',
        approved_summary: 'Edited paragraph.',
        pending: false,
        summaries_revision: 2,
      });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel />); });
    const approved = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Approved summary"]')!;
    const textarea = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Proposed summary"]')!;
    expect(approved.readOnly).toBe(true);
    expect(approved.value).toBe('Same shaped paragraph.');
    for (const className of ['min-h-[21rem]', 'font-sans', 'text-sm', 'leading-5', 'tracking-normal', 'overflow-y-scroll', 'focus:overflow-y-auto']) {
      expect(approved.classList.contains(className)).toBe(true);
      expect(textarea.classList.contains(className)).toBe(true);
    }
    Object.defineProperties(approved, {
      scrollHeight: { configurable: true, value: 500 },
      offsetHeight: { configurable: true, value: 338 },
      clientHeight: { configurable: true, value: 336 },
    });
    await act(async () => { approved.dispatchEvent(new FocusEvent('focusin', { bubbles: true })); });
    expect(approved.style.height).toBe('502px');
    const button = [...container.querySelectorAll('button')].find(node => node.textContent === 'Approve')!;
    await act(async () => { approved.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: button })); });
    expect(approved.style.height).toBe('502px');
    await act(async () => { approved.dispatchEvent(new FocusEvent('focusout', { bubbles: true })); });
    expect(approved.style.height).toBe('');
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'Edited paragraph.');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const saveButton = [...container.querySelectorAll('button')].find(node => node.textContent === 'Save + approve')!;
    await act(async () => { saveButton.click(); });

    expect(transport.invoke).toHaveBeenLastCalledWith('update_soul_summary', expect.objectContaining({
      kind: 'narrative_self',
      summary: 'Edited paragraph.',
    }));
    expect(container.textContent).not.toContain('Narrative Self');
    await act(async () => { root.unmount(); });
  });

  it('retires a conflicting review without offering refresh', async () => {
    const onStale = vi.fn();
    transport.invoke.mockResolvedValue({
      items: [],
      categories: [{ id: 'category:c1', label: 'Edited category', summary: 'draft' }],
      soul_summaries: [],
      summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
    const input = container.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(input, 'Changed category');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect([...container.querySelectorAll('button')].find(button => button.textContent === 'Refresh')?.disabled).toBe(true);
    await act(async () => {
      transport.listeners.get('memu-reviews-changed')?.({
        category_id: 'category:c1',
        category: { id: 'category:c1', summary: 'External proposal', members: [], citations: [] },
        summaries_revision: 2,
        pending: true,
      });
    });

    expect(onStale).toHaveBeenCalledOnce();
    const banner = [...container.querySelectorAll('p')].find(node => node.textContent?.includes('read-only snapshot'));
    expect(banner?.textContent).toContain('Memory summaries changed');
    expect(banner?.classList.contains('sticky')).toBe(true);
    expect([...container.querySelectorAll('button')].some(button => button.textContent === 'Refresh')).toBe(false);
    expect([...container.querySelectorAll('textarea')].every(textarea => textarea.readOnly)).toBe(true);
    await act(async () => {
      transport.listeners.get('memu-reviews-changed')?.({
        category_id: 'category:c1',
        category: { id: 'category:c1', summary: 'Approved elsewhere', members: [], citations: [] },
        summaries_revision: 3,
        pending: false,
      });
    });
    expect(container.querySelector('input')).not.toBeNull();
    await act(async () => { root.unmount(); });
  });

  it.each(['day', 'type'])('saves a pending memory %s and explicitly approves without rewriting the text', async field => {
    const item = { id: 'memory:atlas', summary: 'Fictional atlas', memory_type: 'knowledge' };
    transport.invoke.mockResolvedValue({ items: [item], categories: [], soul_summaries: [], summaries_revision: 1 });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      await act(async () => {
        if (field === 'day') {
          const day = container.querySelector<HTMLInputElement>('input[type="date"]')!;
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(day, '2024-02-29');
          day.dispatchEvent(new Event('input', { bubbles: true }));
        } else {
          const type = container.querySelector<HTMLSelectElement>('select[aria-label="Memory type"]')!;
          type.value = 'episode';
          type.dispatchEvent(new Event('change', { bubbles: true }));
        }
      });
      await act(async () => { [...container.querySelectorAll('button')].find(b => b.textContent === 'Save + approve')!.click(); });
      expect(transport.invoke).toHaveBeenCalledWith('update_memory_summary',
        { id: item.id, displayed_summary: item.summary, ...(field === 'day' ? { day: '2024-02-29' } : { memory_type: 'episode' }) });
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('updates clean memory rows and retires dirty conflicting rows', async () => {
    const onStale = vi.fn();
    transport.invoke.mockResolvedValue({
      items: [{
        id: 'memory:m1', memory_ref: 42, summary: 'old memory', memory_type: 'knowledge',
        happened_at: '2026-04-09T00:00:00+00:00', category_names: ['Test dossier'],
        dossier_usages: [{ id: 'category:c1', name: 'Test dossier', cited: false }],
      }],
      categories: [],
      soul_summaries: [],
      summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
    expect(container.textContent).toContain('M42Used byTest dossier');
    expect(container.textContent?.match(/Test dossier/g)).toHaveLength(1);
    const day = container.querySelector<HTMLInputElement>('input[type="date"]')!;
    expect(day.value).toBe('2026-04-09');
    await act(async () => {
      transport.listeners.get('atom-updated')?.({
        id: 'memory:m1', content: 'old memory', source: 'profile', approved_at: null, published_at: '2026-04-09',
        source_role: 'peer', speaker_label: 'Guest',
      });
    });
    expect(container.querySelector<HTMLSelectElement>('select[aria-label="Memory type"]')?.value).toBe('profile');
    expect(container.textContent).toContain('Source: peer / Guest');
    await act(async () => {
      transport.listeners.get('atom-updated')?.({
        id: 'memory:m1', content: 'external memory', approved_at: null, published_at: null,
        source_role: null, speaker_label: null,
      });
    });
    expect(day.value).toBe('');
    expect(container.textContent).toContain('Source: unknown');
    const textarea = container.querySelector('textarea')!;
    expect(textarea.value).toBe('external memory');

    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'local draft');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      transport.listeners.get('atom-updated')?.({
        id: 'memory:m1', content: 'new external memory', approved_at: null,
      });
    });

    expect(onStale).toHaveBeenCalledOnce();
    expect(textarea.value).toBe('local draft');
    expect(textarea.readOnly).toBe(true);
    await act(async () => { root.unmount(); });
  });

  it('adds a Soul-edited memory and advances its before/after pair without replacing another draft', async () => {
    transport.invoke.mockResolvedValue({ items: [{ id: 'memory:other', summary: 'Other memory' }],
      categories: [{
        id: 'category:c1', label: 'Field notes', summary: 'See [M27]',
        citations: [{ ref: '[M27]', memory_id: 'm2', summary: 'First' }],
      }], soul_summaries: [], summaries_revision: 1 });
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const draft = container.querySelector('textarea')!;
      const dossierDraft = container.querySelector<HTMLTextAreaElement>('[aria-label="Proposed summary"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'Local draft');
        draft.dispatchEvent(new Event('input', { bubbles: true }));
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(dossierDraft, 'Local dossier');
        dossierDraft.dispatchEvent(new Event('input', { bubbles: true }));
      });
      for (const [before, after] of [['First', 'Second'], ['Second', 'Third']]) {
        const change = normalizeServerEvent({ type: 'MemuMemoryEdited', atom: {
          id: 'memory:m2', content: after, previous_summary: before, approved_at: null,
          memory_ref: 27, source: 'knowledge', tags: [], dossier_usages: [],
          published_at: '2026-05-10T23:30:00-05:00',
        } })!;
        await act(async () => { transport.listeners.get(change.event)?.(change.payload); });
        expect(container.querySelector<HTMLInputElement>('input[type="date"]')?.value).toBe('2026-05-10');
        expect(container.querySelector<HTMLTextAreaElement>('[aria-label="Before last edit"]')?.value).toBe(before);
        expect(container.querySelector<HTMLTextAreaElement>('[aria-label="After"]')?.value).toBe(after);
        expect([...container.querySelectorAll('button')].find(button => button.textContent === 'M27')?.title).toBe(after);
        expect(draft.value).toBe('Local draft');
        expect(draft.readOnly).toBe(false);
        expect(dossierDraft.value).toBe('Local dossier');
      }
      expect(transport.invoke).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('does not let an in-flight reload restore a memory changed by an event', async () => {
    let finishLoad!: (value: unknown) => void;
    transport.invoke
      .mockImplementationOnce(() => new Promise(resolve => { finishLoad = resolve; }))
      .mockResolvedValueOnce({ items: [], categories: [], soul_summaries: [], summaries_revision: 1 });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel />); });
    await act(async () => {
      transport.listeners.get('atom-updated')?.({
        id: 'memory:m1', content: 'approved elsewhere', approved_at: '2026-01-01T00:00:00Z',
      });
      finishLoad({
        items: [{ id: 'memory:m1', summary: 'stale pending row', memory_type: 'knowledge' }],
        categories: [],
        soul_summaries: [],
        summaries_revision: 1,
      });
    });

    expect(container.textContent).not.toContain('stale pending row');
    expect(transport.invoke).toHaveBeenCalledTimes(2);
    await act(async () => { root.unmount(); });
  });

  it.each([false, true])('handles a memory deleted elsewhere without losing a dirty draft (%s)', async (dirty) => {
    const onStale = vi.fn();
    transport.invoke.mockResolvedValueOnce({
      items: [{ id: 'memory:m1', summary: 'pending memory', memory_type: 'knowledge' }],
      categories: [], soul_summaries: [], summaries_revision: 1,
    }).mockResolvedValueOnce({
      items: [], categories: [], soul_summaries: [], summaries_revision: 1,
      recent_removals: [{ memory_id: 'm1', memory_ref: 42 }],
    });
    const container = document.createElement('div');
    const root = createRoot(container);
    await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
    try {
      const textarea = container.querySelector('textarea')!;
      if (dirty) {
        await act(async () => {
          Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'local draft');
          textarea.dispatchEvent(new Event('input', { bubbles: true }));
        });
      }
      await act(async () => { transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:other' }); });
      expect(container.querySelector('textarea')).not.toBeNull();
      expect(onStale).not.toHaveBeenCalled();
      await act(async () => { transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:m1', by_agent: true }); });
      if (dirty) {
        expect(textarea.value).toBe('local draft');
        expect(textarea.readOnly).toBe(true);
        expect(onStale).toHaveBeenCalledOnce();
        expect(transport.invoke).toHaveBeenCalledTimes(1);
      } else {
        expect(container.querySelector('textarea')).toBeNull();
        expect(onStale).not.toHaveBeenCalled();
        expect(container.querySelector('details')?.textContent).toContain('[M42]');
        expect(transport.invoke).toHaveBeenCalledTimes(2);
      }
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('does not let an in-flight reload restore a deleted memory', async () => {
    let finishLoad!: (value: unknown) => void;
    transport.invoke
      .mockImplementationOnce(() => new Promise(resolve => { finishLoad = resolve; }))
      .mockResolvedValueOnce({ items: [], categories: [], soul_summaries: [], summaries_revision: 1 });
    const container = document.createElement('div');
    const root = createRoot(container);
    await act(async () => { root.render(<PendingReviewPanel />); });
    try {
      await act(async () => {
        transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:m1' });
        finishLoad({
          items: [{ id: 'memory:m1', summary: 'deleted pending row', memory_type: 'knowledge' }],
          categories: [], soul_summaries: [], summaries_revision: 1,
        });
      });
      expect(container.querySelector('textarea')).toBeNull();
      expect(transport.invoke).toHaveBeenCalledTimes(2);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('does not retire a draft on its own delete while another review is busy (%s)', async (concurrent) => {
    const onStale = vi.fn();
    const container = document.createElement('div');
    transport.invoke.mockResolvedValueOnce({
      items: [
        { id: 'memory:m1', summary: 'pending memory', memory_type: 'knowledge' },
        ...(concurrent ? [{ id: 'memory:m2', summary: 'other memory', memory_type: 'knowledge' }] : []),
      ],
      categories: [], soul_summaries: [], summaries_revision: 1,
    }).mockImplementationOnce(async () => {
      if (concurrent) {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Approve')!.click();
      }
      transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:m1' });
      return { status: 'deleted' };
    }).mockResolvedValueOnce({ status: 'approved' });
    const root = createRoot(container);
    await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
    try {
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'local draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Delete')!.click();
      });
      expect(onStale).not.toHaveBeenCalled();
      expect(container.querySelector('textarea')).toBeNull();
      expect(transport.invoke).toHaveBeenCalledWith('delete_memory', { id: 'memory:m1', displayed_summary: 'pending memory' });
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('locks only the saving memory until its request finishes (%s)', async (succeeds) => {
    let finishSave!: (result: unknown) => void;
    let failSave!: (error: unknown) => void;
    transport.invoke.mockResolvedValueOnce({
      items: [
        { id: 'memory:m1', summary: 'pending memory', memory_type: 'knowledge' },
        { id: 'memory:m2', summary: 'other memory', memory_type: 'knowledge' },
      ],
      categories: [], soul_summaries: [], summaries_revision: 1,
    }).mockImplementationOnce(() => new Promise((resolve, reject) => { finishSave = resolve; failSave = reject; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => { root.render(<PendingReviewPanel />); });
      const [textarea, other] = container.querySelectorAll('textarea');
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'saving draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')!.click();
      });
      expect(transport.invoke).toHaveBeenLastCalledWith('update_memory_summary', {
        id: 'memory:m1', summary: 'saving draft', displayed_summary: 'pending memory',
      });
      expect(other.readOnly).toBe(false);
      expect(textarea.readOnly).toBe(true);
      await act(async () => {
        if (succeeds) finishSave({ status: 'approved' });
        else failSave('Fictional save failed');
      });
      expect(container.contains(textarea)).toBe(!succeeds);
      if (!succeeds) {
        expect(textarea.value).toBe('saving draft');
        expect(textarea.readOnly).toBe(false);
      }
      expect(other.readOnly).toBe(false);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each([false, true])('keeps a retired draft when its pending save finishes (%s)', async (succeeds) => {
    const onStale = vi.fn();
    let failSave!: (error: unknown) => void;
    let finishSave!: (result: unknown) => void;
    transport.invoke.mockResolvedValueOnce({
      items: [{ id: 'memory:m1', summary: 'pending memory', memory_type: 'knowledge' }],
      categories: [], soul_summaries: [], summaries_revision: 1,
    }).mockImplementationOnce(() => new Promise((resolve, reject) => { finishSave = resolve; failSave = reject; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
    try {
      const textarea = container.querySelector('textarea')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(textarea, 'saving draft');
        textarea.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Save + approve')!.click();
      });
      await act(async () => {
        // A committed save can be deleted using its new summary before its HTTP response arrives.
        if (succeeds) transport.listeners.get('atom-updated')?.({ id: 'memory:m1', content: 'saving draft', approved_at: '2026-01-01T00:00:00Z' });
        transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:m1' });
        if (succeeds) finishSave({ status: 'approved' });
        else failSave('memory not found');
      });
      expect(container.contains(textarea)).toBe(true);
      expect(textarea.value).toBe('saving draft');
      expect(textarea.readOnly).toBe(true);
      expect(onStale).toHaveBeenCalledOnce();
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it.each(['category', 'soul'])('keeps a retired %s review when its pending approval succeeds', async (kind) => {
    let finishApprove!: (result: unknown) => void;
    const review = { id: `${kind}:fictional`, kind: 'narrative_self', label: 'Fictional review', summary: 'Review prose' };
    transport.invoke.mockResolvedValueOnce({
      items: [{ id: 'memory:m1', summary: 'pending memory', memory_type: 'knowledge' }],
      categories: kind === 'category' ? [review] : [],
      soul_summaries: kind === 'soul' ? [review] : [], summaries_revision: 1,
    }).mockImplementationOnce(() => new Promise(resolve => { finishApprove = resolve; }));
    const container = document.createElement('div');
    const root = createRoot(container);
    await act(async () => { root.render(<PendingReviewPanel />); });
    try {
      const memory = container.querySelector('textarea')!;
      const prose = container.querySelector('textarea[aria-label="Proposed summary"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set?.call(memory, 'local draft');
        memory.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        [...container.querySelectorAll('button')].find(button => button.textContent === 'Approve')!.click();
      });
      await act(async () => {
        transport.listeners.get('memu-memory-deleted')?.({ id: 'memory:m1' });
        finishApprove({ ...review, pending: false, summaries_revision: 2 });
      });
      expect(container.contains(prose)).toBe(true);
      expect(memory.value).toBe('local draft');
      expect(memory.readOnly).toBe(true);
    } finally {
      await act(async () => { root.unmount(); });
    }
  });

  it('retires instead of reloading over a draft when a soul event has no revision', async () => {
    const onStale = vi.fn();
    transport.invoke.mockResolvedValue({
      items: [],
      categories: [{ id: 'category:c1', label: 'Category', summary: 'original' }],
      soul_summaries: [],
      summaries_revision: 1,
    });
    const container = document.createElement('div');
    const root = createRoot(container);

    await act(async () => { root.render(<PendingReviewPanel onStale={onStale} />); });
    const input = container.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(input, 'local title');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      transport.listeners.get('memu-soul-summary-changed')?.({ kind: 'narrative_self', summary: 'external' });
    });

    expect(onStale).toHaveBeenCalledOnce();
    expect(container.querySelector('input')?.value).toBe('local title');
    expect(transport.invoke).toHaveBeenCalledTimes(1);
    await act(async () => { root.unmount(); });
  });
});

it.each(['approval before Created', 'deletion before Created', 'approval during detail', 'Created during read'] as const)('%s keeps Approvals current', async order => {
  sessionStorage.setItem('openalma.user', 'TestOwner');
  sessionStorage.setItem('openalma.soul', 'TestSoul');
  const atom = { id: 'memory:kite', approved_at: null, content: 'A kite crossed the observatory.', source: 'episode', tags: [] };
  const review = { id: atom.id, summary: atom.content, memory_type: atom.source };
  const snapshot = (items: unknown[]) => ({ items, categories: [], soul_summaries: [], summaries_revision: 1 });
  let finish: ((value: unknown) => void) | undefined;
  const approved = { ...atom, approved_at: '2026-12-08' };
  transport.invoke.mockImplementation((command: string) => {
    if (command === 'get_atom') {
      if (order === 'approval during detail' && !finish) return new Promise(resolve => { finish = resolve; });
      if (order === 'deletion before Created') return Promise.resolve({ ...atom, historical: true });
      return Promise.resolve(order.startsWith('approval') ? approved : atom);
    }
    if (order !== 'Created during read') return Promise.resolve(snapshot([review]));
    if (finish) return Promise.resolve(snapshot([review]));
    return new Promise(resolve => { finish = resolve; });
  });
  const container = document.createElement('div');
  const root = createRoot(container);
  try {
    await act(async () => { root.render(<PendingReviewPanel />); });
    await act(async () => {
      if (order === 'approval before Created') {
        transport.listeners.get('atom-updated')?.(approved);
      } else if (order === 'deletion before Created') {
        transport.listeners.get('memu-memory-deleted')?.({ id: atom.id });
      }
      transport.listeners.get('memu-memory-created')?.({ atom, user_id: 'TestOwner', soul_id: 'TestSoul' });
      if (order === 'Created during read') finish!(snapshot([]));
      if (order === 'approval during detail') {
        transport.listeners.get('atom-updated')?.(approved);
        finish!(atom);
      }
    });
    expect([...container.querySelectorAll('textarea')].map(row => row.value))
      .toEqual(order === 'Created during read' ? [atom.content] : []);
    if (order === 'Created during read') {
      expect(transport.invoke.mock.calls.filter(([command]) => command === 'list_pending_memu_reviews')).toHaveLength(2);
    }
  } finally {
    await act(async () => { root.unmount(); });
    sessionStorage.clear();
  }
});
