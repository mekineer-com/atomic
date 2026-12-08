import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { useEmbeddingEvents } from './useEmbeddingEvents';
import { useAtomsStore, type AtomSummary, type SemanticSearchResult } from '../stores/atoms';
import { useCanvasStore } from '../stores/canvas';
import { useTagsStore } from '../stores/tags';
import { useUIStore } from '../stores/ui';

const { handlers, invoke } = vi.hoisted(() => ({ handlers: new Map<string, (event: {id: string}) => void>(), invoke: vi.fn() }));
vi.mock('../lib/transport', () => ({
  TRANSPORT_CHANGED_EVENT: 'transport-changed', TRANSPORT_CONNECTION_EVENT: 'transport-connection',
  getTransport: () => ({ invoke, subscribe: (event: string, callback: (payload: {id: string}) => void) => {
    handlers.set(event, callback); return () => handlers.delete(event);
  } }),
}));
vi.mock('../lib/openalma-identity', () => ({ currentIdentity: () => ({ userId: 'TestOwner', soulId: 'TestSoul' }) }));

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
