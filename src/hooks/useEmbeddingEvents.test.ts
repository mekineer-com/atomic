import { act, createElement } from 'react';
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
    invoke.mockResolvedValue({ databases: [] });
    useUIStore.setState({ knowledgeSource: 'memories' });
    useAtomsStore.getState().reset();
    useAtomsStore.setState({ initialLoadComplete: true });
    await act(async () => root.render(createElement(Subscriber)));
    const invalidation = useCanvasStore.getState().canvasInvalidation;
    publish(pending, 'OtherSoul');
    expect(useCanvasStore.getState().canvasInvalidation).toBe(invalidation);
    expect(useAtomsStore.getState().atoms).toEqual([]);
    useAtomsStore.setState({ currentTagFilter: 'category:observatory' });
    publish({ ...pending, id: 'memory:unfiled' });
    expect(useCanvasStore.getState().canvasInvalidation).toBe(invalidation + 1);
    expect(useAtomsStore.getState().atoms).toEqual([]);
    useAtomsStore.setState({ currentTagFilter: null });
    invoke.mockResolvedValueOnce(approved);
    if (!httpFirst) publish(approved);
    await useAtomsStore.getState().createAtom('A fictional star atlas.');
    if (httpFirst) publish(approved);
    publish(pending);
    publish(pending);
    expect(useAtomsStore.getState()).toMatchObject({
      atoms: [pending, approved], totalCount: 2, currentOffset: 2, hasMore: false,
    });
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
