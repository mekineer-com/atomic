import { act, createElement } from 'react';
import { toast } from 'sonner';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { useEmbeddingEvents } from './useEmbeddingEvents';
import { useAtomsStore, type AtomSummary, type SemanticSearchResult } from '../stores/atoms';
import { useCanvasStore } from '../stores/canvas';
import { useTagsStore } from '../stores/tags';
import { useUIStore } from '../stores/ui';
import { normalizeServerEvent } from '../lib/transport/event-normalizer';

const { handlers, invoke } = vi.hoisted(() => ({
  handlers: new Map<string, (event: {id: string} | Record<string, unknown>) => void>(),
  invoke: vi.fn(),
}));
vi.mock('../lib/transport', () => {
  const transport = { invoke, subscribe: (event: string, callback: (payload: {id: string} | Record<string, unknown>) => void) => {
    handlers.set(event, callback); return () => handlers.delete(event);
  } };
  return {
    TRANSPORT_CHANGED_EVENT: 'transport-changed', TRANSPORT_CONNECTION_EVENT: 'transport-connection',
    getTransport: () => transport,
  };
});
vi.mock('../lib/openalma-identity', () => ({ currentIdentity: () => ({ userId: 'TestOwner', soulId: 'TestSoul' }) }));

it('invalidates the canvas for a merge or a link change, closing only the duplicate reader', async () => {
  const root = createRoot(document.createElement('div'));
  const remove = vi.spyOn(useUIStore.getState(), 'removeAtomFromTabs').mockImplementation(() => {});
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  try {
    invoke.mockReset().mockResolvedValue({ databases: [] });
    await act(async () => root.render(createElement(Subscriber)));
    const before = useCanvasStore.getState().canvasInvalidation;
    const event = normalizeServerEvent({ type: 'MemuEntityMerged', keep_id: 'keeper',
      duplicate_id: 'duplicate', user_id: 'TestOwner', soul_id: 'TestSoul' })!;
    await act(async () => handlers.get(event.event)?.(event.payload as Record<string, unknown>));
    expect(remove).toHaveBeenCalledExactlyOnceWith('entity:duplicate');
    expect(useCanvasStore.getState().canvasInvalidation).toBe(before + 1);
    for (const soul_id of ['OtherSoul', 'TestSoul']) {
      const link = normalizeServerEvent({ type: 'MemuMemoryLinkChanged', user_id: 'TestOwner', soul_id,
        action: 'add', from: 7, relation: 'causes', to: 9 })!;
      await act(async () => handlers.get(link.event)?.(link.payload as Record<string, unknown>));
    }
    expect(useCanvasStore.getState().canvasInvalidation).toBe(before + 2);
    expect(remove).toHaveBeenCalledTimes(1);
  } finally {
    await act(async () => root.unmount());
    remove.mockRestore();
    vi.unstubAllGlobals();
  }
});

it.each([true, false])('inserts committed memories once (HTTP first: %s)', async (httpFirst) => {
  const previous = useAtomsStore.getState();
  const previousSource = useUIStore.getState().knowledgeSource;
  const root = createRoot(document.createElement('div'));
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  const approved = { id: 'memory:atlas', source: 'knowledge', approved_at: '2026-12-08T10:00:00Z',
    updated_at: '2026-12-08T10:00:00Z', tags: [] };
  const pending = { ...approved, id: 'memory:kite', source: 'episode', approved_at: null,
    published_at: '2026-12-06', memory_ref: 42 };
  const publish = (atom: object, soul_id = 'TestSoul') => {
    const event = normalizeServerEvent({ type: 'MemuMemoryCreated', atom, user_id: 'TestOwner', soul_id });
    if (event) handlers.get(event.event)?.(event.payload as Record<string, unknown>);
  };
  try {
    invoke.mockReset().mockImplementation((command: string, args?: { id?: string }) => Promise.resolve(
      command === 'create_atom' ? approved : command === 'get_atom'
        ? args?.id === approved.id ? approved : { ...pending, id: args?.id }
        : { databases: [] },
    ));
    useUIStore.setState({ knowledgeSource: 'memories' });
    useAtomsStore.getState().reset();
    useAtomsStore.setState({ initialLoadComplete: true });
    await act(async () => root.render(createElement(Subscriber)));
    const invalidation = useCanvasStore.getState().canvasInvalidation;
    publish(pending, 'OtherSoul');
    expect(useCanvasStore.getState().canvasInvalidation).toBe(invalidation);
    expect(useAtomsStore.getState().atoms).toEqual([]);
    useAtomsStore.setState({ currentTagFilter: 'category:observatory' });
    await act(async () => publish({ ...pending, id: 'memory:unfiled' }));
    expect(useCanvasStore.getState().canvasInvalidation).toBe(invalidation + 1);
    expect(useAtomsStore.getState().atoms).toEqual([]);
    useAtomsStore.setState({ currentTagFilter: null });
    if (!httpFirst) await act(async () => publish(approved));
    await useAtomsStore.getState().createAtom('A fictional star atlas.', undefined, undefined, '2024-02-29');
    expect(invoke).toHaveBeenCalledWith('create_atom', expect.objectContaining({ publishedAt: '2024-02-29' }));
    if (httpFirst) await act(async () => publish(approved));
    await act(async () => publish(pending));
    await act(async () => publish(pending));
    expect(useAtomsStore.getState()).toMatchObject({
      atoms: [pending, approved], totalCount: 2, currentOffset: 2, hasMore: false,
    });
    expect(invoke.mock.calls.filter(([command]) => command === 'get_atom')).toHaveLength(httpFirst ? 2 : 3);
  } finally {
    await act(async () => root.unmount());
    useAtomsStore.setState(previous);
    useUIStore.setState({ knowledgeSource: previousSource });
    vi.unstubAllGlobals();
  }
});

it('removes a deleted memory from the list and search without mounting Approvals', async () => {
  const previous = useAtomsStore.getState();
  const previousSource = useUIStore.getState().knowledgeSource;
  const fetchTags = vi.spyOn(useTagsStore.getState(), 'fetchTags').mockResolvedValue();
  const root = createRoot(document.createElement('div'));
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  try {
    invoke.mockResolvedValue({ databases: [] });
    useUIStore.setState({ knowledgeSource: 'memories' });
    const deleted = { id: 'memory:removed' }, kept = { id: 'memory:kept' };
    useAtomsStore.setState({ atoms: [deleted, kept] as AtomSummary[], totalCount: 2,
      semanticSearchResults: [deleted, kept] as SemanticSearchResult[] });
    await act(async () => root.render(createElement(Subscriber)));
    const invalidate = useCanvasStore.getState().canvasInvalidation;
    await act(async () => handlers.get('memu-memory-deleted')?.(deleted));
    expect(useAtomsStore.getState().atoms).toEqual([kept]);
    expect(useAtomsStore.getState().semanticSearchResults).toEqual([kept]);
    expect(useAtomsStore.getState().totalCount).toBe(1);
    expect(useCanvasStore.getState().canvasInvalidation).toBe(invalidate + 1);
    expect(fetchTags).toHaveBeenCalledTimes(1);
    await act(async () => handlers.get('memu-memory-deleted')?.(deleted));
    expect(useAtomsStore.getState().totalCount).toBe(1);
    useAtomsStore.setState({ currentTagFilter: 'category:c1', hasMore: true, totalCount: 12 });
    invoke.mockResolvedValueOnce({ total_count: 11 });
    await act(async () => handlers.get('memu-memory-deleted')?.({ id: 'memory:unloaded' }));
    expect(invoke).toHaveBeenLastCalledWith('list_atoms', { tagId: 'category:c1', limit: 1 });
    expect(useAtomsStore.getState().totalCount).toBe(11);
    useUIStore.setState({ knowledgeSource: 'workspace' });
    await act(async () => handlers.get('memu-memory-deleted')?.(kept));
    expect(useAtomsStore.getState().atoms).toEqual([kept]);
  } finally {
    await act(async () => root.unmount());
    useAtomsStore.setState(previous);
    useUIStore.setState({ knowledgeSource: previousSource });
    vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
});

it('reconciles an edit without reloading the filtered pages', async () => {
  const previous = useAtomsStore.getState();
  const previousSource = useUIStore.getState().knowledgeSource;
  vi.spyOn(useTagsStore.getState(), 'fetchTags').mockResolvedValue();
  const root = createRoot(document.createElement('div'));
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  const tag = { id: 'category:c1', name: 'Dossier', parent_id: null, created_at: '' };
  const kept = { id: 'memory:kept', updated_at: '2026-12-01', tags: [tag] } as AtomSummary;
  const changed = { id: 'memory:changed', updated_at: '2026-12-08', tags: [tag] };
  const rows = () => useAtomsStore.getState().atoms.map(({ id, tags }) => [id, tags.map(tag => tag.id)]);
  try {
    invoke.mockReset().mockResolvedValue({ databases: [] });
    useUIStore.setState({ knowledgeSource: 'memories' });
    useAtomsStore.setState({ atoms: [kept], currentTagFilter: tag.id, totalCount: 3, currentOffset: 1,
      hasMore: true, initialLoadComplete: true, nextCursor: kept.updated_at, nextCursorId: kept.id });
    await act(async () => root.render(createElement(Subscriber)));
    await act(async () => handlers.get('atom-updated')?.({ ...changed, tags: [] }));
    expect(rows()).toEqual([[kept.id, [tag.id]]]);
    await act(async () => handlers.get('atom-updated')?.(changed));
    expect(rows()).toEqual([[changed.id, [tag.id]], [kept.id, [tag.id]]]);
    expect(useAtomsStore.getState()).toMatchObject({
      totalCount: 3, currentOffset: 2, hasMore: true, nextCursor: kept.updated_at, nextCursorId: kept.id,
    });

    const older = { id: 'memory:older', updated_at: '2026-11-01', tags: [tag] };
    invoke.mockResolvedValueOnce({ atoms: [older], total_count: 3 });
    await act(async () => useAtomsStore.getState().fetchNextPage());
    expect(invoke).toHaveBeenLastCalledWith('list_atoms', expect.objectContaining({
      tagId: tag.id, cursor: kept.updated_at, cursorId: kept.id,
    }));
    expect(rows()).toEqual([[changed.id, [tag.id]], [kept.id, [tag.id]], [older.id, [tag.id]]]);
    expect(useAtomsStore.getState().hasMore).toBe(false);
  } finally {
    await act(async () => root.unmount());
    useAtomsStore.setState(previous);
    useUIStore.setState({ knowledgeSource: previousSource });
    vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
});

it('keeps detached chips out of the list and search after a late filing for an unloaded dossier', async () => {
  const previous = useAtomsStore.getState();
  const previousSource = useUIStore.getState().knowledgeSource;
  vi.spyOn(useTagsStore.getState(), 'fetchTags').mockResolvedValue();
  const root = createRoot(document.createElement('div'));
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  const tag = { id: 'category:atlas', name: 'Atlas', parent_id: null, created_at: '' };
  const memory: AtomSummary = { id: 'memory:m1', title: 'Fictional atlas', snippet: 'Fictional notes',
    source: 'knowledge', source_url: null, published_at: null, created_at: '2026-12-01', updated_at: '2026-12-08',
    embedding_status: 'complete', tagging_status: 'skipped', tags: [tag] };
  const other = { ...memory, id: 'memory:m2', tags: [] };
  const publish = (revision: number, attached: boolean) => {
    const event = normalizeServerEvent({
      type: 'MemuReviewsChanged', category_id: tag.id, memory_id: memory.id, summaries_revision: revision,
      category: { id: tag.id, label: tag.name, created_at: tag.created_at,
        members: [
          ...(attached ? [{ id: memory.id, status: 'Active' }] : []),
          ...(revision >= 16 ? [{ id: other.id, status: 'Active' }] : []),
        ] },
    })!;
    handlers.get(event.event)?.(event.payload as Record<string, unknown>);
  };
  try {
    invoke.mockReset().mockResolvedValue({ databases: [] });
    useUIStore.setState({ knowledgeSource: 'memories' });
    useAtomsStore.getState().reset();
    useAtomsStore.setState({ atoms: [memory, other], initialLoadComplete: true, totalCount: 2, semanticSearchResults: [{
      ...memory, content: '', similarity_score: 1, matching_chunk_content: '', matching_chunk_index: 0,
    }] });
    await act(async () => root.render(createElement(Subscriber)));
    await act(async () => publish(16, false));
    expect(useAtomsStore.getState().atoms[0].tags).toEqual([]);
    await act(async () => publish(15, true));
    expect(useAtomsStore.getState().atoms.map(row => row.tags)).toEqual([[], [tag]]);
    expect(useAtomsStore.getState().semanticSearchResults?.[0].tags).toEqual([]);
    await act(async () => publish(17, true));
    expect(useAtomsStore.getState().atoms[0].tags).toEqual([tag]);
    useAtomsStore.getState().reset();
    useAtomsStore.setState({ atoms: [{ ...memory, tags: [] }] });
    await act(async () => publish(1, true));
    expect(useAtomsStore.getState().atoms[0].tags).toEqual([tag]);
  } finally {
    await act(async () => root.unmount());
    useAtomsStore.setState(previous);
    useUIStore.setState({ knowledgeSource: previousSource });
    vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
});

it.each(['detached', 'reused'])('updates chips and rejects a late membership page with a %s cursor', async (cursor) => {
  const previous = useAtomsStore.getState();
  const previousSource = useUIStore.getState().knowledgeSource;
  vi.spyOn(useTagsStore.getState(), 'fetchTags').mockResolvedValue();
  const root = createRoot(document.createElement('div'));
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  const tag = { id: 'category:c1', name: 'Dossier', parent_id: null, created_at: '' };
  const dossier: AtomSummary = { id: tag.id, title: 'Dossier', snippet: 'Fictional notes',
    source: 'category', source_url: null, published_at: null, created_at: '2026-12-01', updated_at: '2026-12-08',
    embedding_status: 'complete', tagging_status: 'skipped', tags: [] };
  const memory = { ...dossier, id: 'memory:m1', source: 'knowledge', updated_at: '2026-12-02', tags: [tag] };
  const older = { ...memory, id: 'memory:m2', updated_at: '2026-12-01' };
  const member = (id: string) => ({ id, status: 'Active' });
  const change = (attached: boolean) => ({
    category_id: tag.id, memory_id: memory.id, summaries_revision: attached ? 1 : 2,
    category: { ...dossier, label: tag.name, members: attached ? [member(memory.id), member(older.id)] : [member(older.id)] },
  });
  try {
    invoke.mockReset().mockResolvedValue({ databases: [] });
    useUIStore.setState({ knowledgeSource: 'memories' });
    useAtomsStore.setState({ atoms: [dossier, { ...memory, tags: [] }], currentTagFilter: null,
      initialLoadComplete: true, totalCount: 3, semanticSearchResults: [{
        ...memory, tags: [], content: '', similarity_score: 1, matching_chunk_content: '', matching_chunk_index: 0,
      }] });
    await act(async () => root.render(createElement(Subscriber)));
    await act(async () => handlers.get('memu-reviews-changed')?.(change(true)));
    expect(useAtomsStore.getState().atoms.find(row => row.id === memory.id)?.tags.map(t => t.name)).toEqual([tag.name]);
    expect(useAtomsStore.getState().semanticSearchResults?.[0].tags.map(t => t.name)).toEqual([tag.name]);
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(['get_all_pipeline_statuses']);

    const anchor = cursor === 'detached' ? memory : dossier;
    useAtomsStore.setState({ currentTagFilter: tag.id, nextCursor: anchor.updated_at, nextCursorId: anchor.id, hasMore: true });
    let finish!: (page: unknown) => void;
    invoke.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    const pending = useAtomsStore.getState().fetchNextPage();
    expect(invoke).toHaveBeenLastCalledWith('list_atoms', expect.objectContaining({ cursorId: anchor.id }));
    await act(async () => handlers.get('memu-reviews-changed')?.(change(false)));
    await act(async () => handlers.get('memu-reviews-changed')?.(change(true)));
    finish({ atoms: [memory, older], total_count: 3, next_cursor: older.updated_at, next_cursor_id: older.id });
    await pending;
    expect(useAtomsStore.getState()).toMatchObject({
      atoms: [expect.objectContaining({ id: dossier.id })],
      totalCount: 2, nextCursorId: cursor === 'detached' ? null : anchor.id, hasMore: true, isLoadingMore: false,
    });
    expect(useAtomsStore.getState().semanticSearchResults?.[0].tags).toEqual([]);

    invoke.mockResolvedValueOnce({ atoms: [dossier, older], total_count: 2 });
    await useAtomsStore.getState().fetchNextPage();
    expect(invoke).toHaveBeenLastCalledWith('list_atoms', {
      tagId: tag.id, limit: 50, offset: 0,
      ...(cursor === 'reused' && { cursor: anchor.updated_at, cursorId: anchor.id }),
    });
    expect(useAtomsStore.getState().atoms.map(row => row.id)).toEqual([dossier.id, older.id]);
    expect(useAtomsStore.getState().hasMore).toBe(false);
  } finally {
    await act(async () => root.unmount());
    useAtomsStore.setState(previous);
    useUIStore.setState({ knowledgeSource: previousSource });
    vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
});

it.each(['edit during read', 'delete during read', 'delete before Created', 'delete before HTTP', 'detail fails after HTTP commit'] as const)('%s keeps the Memories list current', async order => {
  const previous = useAtomsStore.getState();
  const previousSource = useUIStore.getState().knowledgeSource;
  const root = createRoot(document.createElement('div'));
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function Subscriber() { useEmbeddingEvents(); return null; }
  const atom = { id: 'memory:atlas', title: 'Moon atlas', content: 'Old moon atlas', snippet: 'Old moon atlas',
    updated_at: '2026-12-07', created_at: '2026-12-07', source: 'knowledge', source_url: null, published_at: null,
    approved_at: null, embedding_status: 'complete' as const, tagging_status: 'skipped' as const, tags: [] };
  const edited = { ...atom, content: 'New moon atlas', snippet: 'New moon atlas', updated_at: '2026-12-08' };
  const page = (row?: typeof atom) => ({ atoms: row ? [row] : [], total_count: row ? 1 : 0 });
  const created = () => handlers.get('memu-memory-created')?.({ atom, user_id: 'TestOwner', soul_id: 'TestSoul' });
  const deleted = () => handlers.get('memu-memory-deleted')?.({ id: atom.id });
  let finish!: (value: unknown) => void;
  const delayed = () => new Promise(resolve => { finish = resolve; });
  const warning = vi.spyOn(toast, 'warning').mockImplementation(() => 'test-warning');
  let removed = false;
  const ownerCreate = order === 'delete before HTTP' || order === 'detail fails after HTTP commit';
  invoke.mockReset().mockImplementation((command: string, args?: { limit?: number }) => {
    if (command === 'create_atom') return delayed();
    if (command === 'get_atom') {
      if (removed && order === 'detail fails after HTTP commit') return Promise.reject('temporarily unavailable');
      return Promise.resolve(ownerCreate && !removed ? atom : null);
    }
    if (command === 'list_atoms' && args?.limit !== 1) {
      if (!finish) return delayed();
      return Promise.resolve(page(order === 'edit during read' ? edited : undefined));
    }
    return Promise.resolve(command === 'get_all_pipeline_statuses' ? { databases: [] } : []);
  });
  try {
    useUIStore.setState({ knowledgeSource: 'memories' });
    useAtomsStore.getState().reset();
    useAtomsStore.setState({ atoms: order.endsWith('read') ? [atom] : [], totalCount: order.endsWith('read') ? 1 : 0,
      hasMore: false, initialLoadComplete: true });
    await act(async () => root.render(createElement(Subscriber)));
    if (order.endsWith('read')) {
      const loading = useAtomsStore.getState().fetchAtoms();
      if (order === 'edit during read') handlers.get('atom-updated')?.(edited);
      else deleted();
      finish(page(atom));
      await loading;
    } else if (order === 'delete before Created') {
      removed = true;
      deleted();
      await act(async () => created());
    } else {
      const creating = useAtomsStore.getState().createAtom('A fictional moon atlas.');
      await act(async () => created());
      expect(useAtomsStore.getState().atoms).toHaveLength(1);
      removed = true;
      deleted();
      finish(atom);
      await expect(creating).resolves.toBeNull();
      expect(warning).toHaveBeenCalledTimes(order === 'detail fails after HTTP commit' ? 1 : 0);
      expect(useAtomsStore.getState().error).toBeNull();
    }
    expect(useAtomsStore.getState().atoms.map(row => [row.id, row.snippet]))
      .toEqual(order === 'edit during read' ? [[atom.id, edited.content]] : []);
    expect(useAtomsStore.getState().totalCount).toBe(order === 'edit during read' ? 1 : 0);
  } finally {
    await act(async () => root.unmount());
    useAtomsStore.setState(previous);
    useUIStore.setState({ knowledgeSource: previousSource });
    warning.mockRestore();
    vi.unstubAllGlobals();
  }
});
