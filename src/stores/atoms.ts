import { create } from 'zustand';
import { toast } from 'sonner';
import { getTransport } from '../lib/transport';
import { cacheKey, readCache, writeCache } from '../lib/cache/idb';
import { currentIdentity } from '../lib/openalma-identity';
import { useDatabasesStore } from './databases';
import { useCanvasStore } from './canvas';
import { useUIStore } from './ui';

export interface MemoryCitation {
  ref: string;
  memory_id: string;
  summary: string;
}

export interface DossierMember {
  id: string;
  memory_id: string;
  memory_ref: string | null;
  summary: string;
  memory_type: string;
  happened_at: string | null;
  created_at: string | null;
  status: 'Active' | 'Inactive';
  cited: boolean;
}

export interface DossierUsage {
  id: string;
  name: string;
  cited: boolean;
  ref?: string | null;
}

export interface RelatedMemory {
  id: string;
  memory_ref: number;
  summary: string;
  relation: 'causes' | 'shapes' | 'evokes' | 'evolved_into' | 'part_of' | 'conflicts_with' | 'parallels';
  outgoing: boolean;
}

export interface DossierFields {
  memory_ref?: number | null;
  related_memories?: RelatedMemory[] | null;
  description?: string | null;
  approved_description?: string | null;
  approved_summary?: string | null;
  category_kind?: 'lore' | 'topic' | 'goal' | null;
  lore_subtype?: string | null;
  anchor_role?: 'soul' | 'user' | null;
  active?: boolean;
  last_evidence_at?: string | null;
  last_revised_at?: string | null;
  citations?: MemoryCitation[];
  members?: DossierMember[];
  dossier_usages?: DossierUsage[];
  summaries_revision?: number;
}

export interface Atom extends DossierFields {
  id: string;
  content: string;
  title: string;
  snippet: string;
  source_url: string | null;
  source: string | null;
  published_at: string | null;
  created_at: string;
  updated_at: string;
  approved_at?: string | null;
  embedding_status: 'pending' | 'processing' | 'complete' | 'failed';
  tagging_status: 'pending' | 'processing' | 'complete' | 'failed' | 'skipped';
  /// Discriminator added in phase-1 of the reports work. `captured`
  /// is what users write or import; `report` is agent-written finding
  /// output. The atom list view filters to `captured` by default, but
  /// API responses (and the reader) carry the field on every atom.
  kind: 'captured' | 'report';
  entity_ids?: string[];
  entity_names?: string[];
}

export interface Tag {
  id: string;
  name: string;
  parent_id: string | null;
  created_at: string;
  category_kind?: 'lore' | 'topic' | 'goal' | null;
  anchor_role?: 'soul' | 'user' | null;
  active?: boolean;
}

export interface AtomWithTags extends Atom {
  historical?: boolean;
  source_role?: string | null;
  speaker_id?: string | null;
  speaker_label?: string | null;
  tags: Tag[];
}

export interface MemoryCreatedEvent {
  atom: AtomWithTags & { approved_at: string | null };
  user_id: string;
  soul_id: string;
}

export function matchesMemoryScope({ user_id, soul_id }: Pick<MemoryCreatedEvent, 'user_id' | 'soul_id'>): boolean {
  const identity = currentIdentity();
  return identity !== null && identity.userId === user_id && identity.soulId === soul_id;
}

export interface DossierChangeDetail extends DossierFields {
  id: string;
  label: string;
  summary: string;
  previous_summary?: string | null;
  created_at: string;
  updated_at: string;
  members: DossierMember[];
  citations: MemoryCitation[];
}

export interface DossierChangeEvent {
  category_id: string;
  summaries_revision: number;
  pending: boolean;
  category?: DossierChangeDetail;
  memory_id?: string;
}

export function dossierAtom({category, summaries_revision}: DossierChangeEvent): AtomWithTags | undefined {
  return category && {
    ...category, title: category.label, content: category.summary, snippet: category.summary,
    summaries_revision, source: 'category', source_url: null, published_at: null,
    kind: 'captured', embedding_status: 'complete', tagging_status: 'skipped', tags: [],
  };
}

export interface AtomSummary extends DossierFields {
  id: string;
  title: string;
  snippet: string;
  source_url: string | null;
  source: string | null;
  published_at: string | null;
  created_at: string;
  updated_at: string;
  approved_at?: string | null;
  embedding_status: 'pending' | 'processing' | 'complete' | 'failed';
  tagging_status: 'pending' | 'processing' | 'complete' | 'failed' | 'skipped';
  tags: Tag[];
}

export interface PaginatedAtoms {
  atoms: AtomSummary[];
  total_count: number;
  limit: number;
  offset: number;
  next_cursor?: string;
  next_cursor_id?: string;
}

export interface SemanticSearchResult extends DossierFields {
  id: string;
  content: string;
  title: string;
  snippet: string;
  source_url: string | null;
  source: string | null;
  published_at: string | null;
  created_at: string;
  updated_at: string;
  approved_at?: string | null;
  embedding_status: 'pending' | 'processing' | 'complete' | 'failed';
  tagging_status: 'pending' | 'processing' | 'complete' | 'failed' | 'skipped';
  tags: Tag[];
  similarity_score: number;
  matching_chunk_content: string;
  matching_chunk_index: number;
}

export interface SimilarAtomResult extends DossierFields {
  id: string;
  content: string;
  title: string;
  snippet: string;
  source_url: string | null;
  source: string | null;
  published_at: string | null;
  created_at: string;
  updated_at: string;
  approved_at?: string | null;
  embedding_status: 'pending' | 'processing' | 'complete' | 'failed';
  tagging_status: 'pending' | 'processing' | 'complete' | 'failed' | 'skipped';
  tags: Tag[];
  similarity_score: number;
  matching_chunk_content: string;
  matching_chunk_index: number;
}

export type SourceFilterType = 'all' | 'manual' | 'external';
export type SortField = 'updated' | 'created' | 'published' | 'title';
export type SortOrder = 'desc' | 'asc';

export interface SourceInfo {
  source: string;
  atom_count: number;
}

export type SearchMode = 'keyword' | 'semantic' | 'hybrid';

// Union type for atoms displayed in grid/list — either summary or search result
export type DisplayAtom = AtomSummary | SemanticSearchResult;

const PAGE_SIZE = 50;

interface AtomsStore {
  atoms: AtomSummary[];
  totalCount: number;
  currentOffset: number;
  hasMore: boolean;
  currentTagFilter: string | null;
  isLoadingInitial: boolean;
  isLoadingMore: boolean;
  error: string | null;
  nextCursor: string | null;
  nextCursorId: string | null;
  // Flips to true after the first successful fetch or cache hydrate. Lets
  // consumers distinguish "truly empty" from "haven't loaded yet" without
  // flashing empty-state UI during cold start.
  initialLoadComplete: boolean;
  membershipRevisions: ReadonlyMap<string, number>;

  // Search state
  searchMode: SearchMode;
  semanticSearchQuery: string;
  semanticSearchResults: SemanticSearchResult[] | null;  // null = not searching
  isSearching: boolean;

  // Filter & sort state
  sourceFilter: SourceFilterType;
  sourceValue: string | null;
  sortBy: SortField;
  sortOrder: SortOrder;
  availableSources: SourceInfo[];

  // Existing methods
  fetchAtoms: (tagId?: string) => Promise<void>;
  fetchAtomsByTag: (tagId: string) => Promise<void>;
  fetchNextPage: () => Promise<void>;
  createAtom: (content: string, sourceUrl?: string, tagIds?: string[], publishedAt?: string) => Promise<AtomWithTags | null>;
  updateAtom: (id: string, content: string, sourceUrl?: string, tagIds?: string[]) => Promise<AtomWithTags>;
  updateAtomContentOnly: (id: string, content: string, sourceUrl?: string, tagIds?: string[], options?: { workspace?: boolean }) => Promise<AtomWithTags>;
  processAtomPipeline: (atomId: string, options?: { workspace?: boolean }) => Promise<void>;
  deleteAtom: (id: string, options?: { workspace?: boolean }) => Promise<void>;
  clearError: () => void;

  // Offline cache
  hydrateFromCache: (dbId?: string | null) => Promise<void>;

  // New methods
  updateAtomStatus: (atomId: string, status: string) => void;
  batchUpdateAtomStatuses: (updates: Array<{atomId: string, status: string}>) => void;
  updateTaggingStatus: (atomId: string, status: string) => void;
  addAtom: (atom: AtomWithTags) => void;
  applyMemoryCreation: (atom: AtomWithTags) => void;
  applyMemoryEdit: (atom: AtomWithTags) => void;
  applyMemoryMembership: (change: DossierChangeEvent) => void;
  search: (query: string) => Promise<void>;
  clearSemanticSearch: () => void;
  setSemanticSearchQuery: (query: string) => void;
  setSearchMode: (mode: SearchMode) => void;
  retryEmbedding: (atomId: string, options?: { workspace?: boolean }) => Promise<void>;
  retryTagging: (atomId: string, options?: { workspace?: boolean }) => Promise<void>;

  // Filter & sort methods
  setSourceFilter: (filter: SourceFilterType) => void;
  setSourceValue: (value: string | null) => void;
  setSortBy: (field: SortField) => void;
  setSortOrder: (order: SortOrder) => void;
  fetchSources: () => Promise<void>;
  hasActiveFilters: () => boolean;
  clearFilters: () => void;
  reset: () => void;
}

/** Convert an AtomWithTags (full content) to AtomSummary shape for the store */
function toSummary(atom: AtomWithTags): AtomSummary {
  return {
    id: atom.id,
    title: atom.title,
    snippet: atom.snippet,
    source_url: atom.source_url,
    source: atom.source,
    published_at: atom.published_at,
    created_at: atom.created_at,
    updated_at: atom.updated_at,
    approved_at: atom.approved_at,
    memory_ref: atom.memory_ref,
    description: atom.description,
    approved_description: atom.approved_description,
    approved_summary: atom.approved_summary,
    category_kind: atom.category_kind,
    lore_subtype: atom.lore_subtype,
    anchor_role: atom.anchor_role,
    active: atom.active,
    last_evidence_at: atom.last_evidence_at,
    last_revised_at: atom.last_revised_at,
    citations: atom.citations,
    dossier_usages: atom.dossier_usages,
    summaries_revision: atom.summaries_revision,
    embedding_status: atom.embedding_status,
    tagging_status: atom.tagging_status,
    tags: atom.tags,
  };
}

function uniqueAtomsById(atoms: AtomSummary[]): AtomSummary[] {
  const seen = new Set<string>();
  const unique: AtomSummary[] = [];

  for (const atom of atoms) {
    if (seen.has(atom.id)) continue;
    seen.add(atom.id);
    unique.push(atom);
  }

  return unique;
}

function upsertAtomSummary(atoms: AtomSummary[], atom: AtomSummary, opts?: { prepend?: boolean }): AtomSummary[] {
  const filtered = atoms.filter((existing) => existing.id !== atom.id);
  return opts?.prepend ? [atom, ...filtered] : [...filtered, atom];
}

function memoryMatchesTag(atom: AtomWithTags, tagId: string | null): boolean {
  return !tagId || atom.tags.some(tag => tag.id.replace(/^category:/, '') === tagId.replace(/^category:/, ''));
}

function compareMemoryRows(a: AtomSummary, b: AtomSummary): number {
  if (a.updated_at !== b.updated_at) return a.updated_at > b.updated_at ? -1 : 1;
  return a.id === b.id ? 0 : a.id > b.id ? -1 : 1;
}

function updateMemoryPage(state: AtomsStore, atom: AtomWithTags) {
  const prior = state.atoms.find(row => row.id === atom.id);
  if (atom.historical || !memoryMatchesTag(atom, state.currentTagFilter)
    || (prior && atom.updated_at < prior.updated_at)
    || (!prior && state.nextCursor && (atom.updated_at < state.nextCursor
      || (atom.updated_at === state.nextCursor && atom.id < (state.nextCursorId ?? ''))))) return state;
  const atoms = upsertAtomSummary(state.atoms, toSummary(atom)).sort(compareMemoryRows);
  const lostCursor = state.nextCursorId === atom.id && atom.updated_at !== state.nextCursor;
  return {
    atoms, currentOffset: atoms.length, hasMore: atoms.length < state.totalCount,
    ...(lostCursor && { nextCursor: null, nextCursorId: null }),
  };
}

let memoryListVersion = 0;
let firstPageRequest = 0;

export function invalidateMemoryList(): void {
  memoryListVersion += 1;
}

// Memories and Approvals receive the same notification synchronously.
const creationReads = new WeakMap<MemoryCreatedEvent, Promise<AtomWithTags | null>>();

// Created carries a commit-time snapshot; edits or deletion can reach us first.
export async function reconcileMemoryCreation(
  creation: string | MemoryCreatedEvent,
  stillCurrent: () => boolean,
  apply: (atom: AtomWithTags) => void,
  version = () => memoryListVersion,
): Promise<AtomWithTags | null> {
  const transport = getTransport();
  const id = typeof creation === 'string' ? creation : creation.atom.id;
  const read = () => transport.invoke<AtomWithTags | null>('get_atom', { id }, { workspace: false });
  let event = typeof creation === 'string' ? null : creation;
  while (stillCurrent() && transport === getTransport()) {
    const before = version();
    let reading = event && creationReads.get(event);
    if (!reading) {
      reading = read();
      if (event) creationReads.set(event, reading);
    }
    event = null;
    const atom = await reading;
    if (!stillCurrent() || transport !== getTransport()) return null;
    if (before !== version()) continue;
    if (!atom || atom.historical) return null;
    apply(atom);
    return atom;
  }
  return null;
}

export const useAtomsStore = create<AtomsStore>((set, get) => ({
  atoms: [],
  totalCount: 0,
  currentOffset: 0,
  hasMore: true,
  currentTagFilter: null,
  isLoadingInitial: false,
  isLoadingMore: false,
  error: null,
  nextCursor: null,
  nextCursorId: null,
  initialLoadComplete: false,
  membershipRevisions: new Map(),

  // Search state
  searchMode: 'hybrid' as SearchMode,
  semanticSearchQuery: '',
  semanticSearchResults: null,
  isSearching: false,

  // Filter & sort state
  sourceFilter: 'all' as SourceFilterType,
  sourceValue: null,
  sortBy: 'updated' as SortField,
  sortOrder: 'desc' as SortOrder,
  availableSources: [],

  fetchAtoms: async (tagId) => {
    const { sourceFilter, sourceValue, sortBy, sortOrder, atoms: existingAtoms } = get();
    const isRefresh = existingAtoms.length > 0;
    const identity = useUIStore.getState().knowledgeSource === 'memories' ? currentIdentity() : null;
    const request = ++firstPageRequest;
    const stillCurrent = () => {
      if (!identity) return true;
      const current = currentIdentity();
      return request === firstPageRequest && useUIStore.getState().knowledgeSource === 'memories'
        && current?.userId === identity.userId && current.soulId === identity.soulId;
    };
    // Only the "default" query — no source filter, default sort — gets cached
    // and hydrated. Everything else is situational (search, filtered views)
    // and the cache would churn without buying much.
    const isDefaultQuery =
      !tagId && sourceFilter === 'all' && !sourceValue && sortBy === 'updated' && sortOrder === 'desc';
    set({
      ...(isRefresh ? {} : { atoms: [], isLoadingInitial: true }),
      error: null, currentTagFilter: tagId ?? null, currentOffset: 0, nextCursor: null, nextCursorId: null,
    });
    try {
      const args: Record<string, unknown> = { limit: PAGE_SIZE, offset: 0 };
      if (tagId) args.tagId = tagId;
      if (sourceFilter !== 'all') args.source = sourceFilter;
      if (sourceValue) args.sourceValue = sourceValue;
      if (sortBy !== 'updated') args.sortBy = sortBy;
      if (sortOrder !== 'desc') args.sortOrder = sortOrder;
      let result: PaginatedAtoms;
      let version: number;
      do {
        version = memoryListVersion;
        result = await getTransport().invoke<PaginatedAtoms>('list_atoms', args);
        if (!stillCurrent()) return;
        // A committed change can invalidate the rows, count, or cursor.
      } while (identity && version !== memoryListVersion);
      const atoms = uniqueAtomsById(result.atoms);
      set({
        atoms,
        totalCount: result.total_count,
        currentOffset: atoms.length,
        hasMore: atoms.length < result.total_count,
        isLoadingInitial: false,
        nextCursor: result.next_cursor ?? null,
        nextCursorId: result.next_cursor_id ?? null,
        initialLoadComplete: true,
      });
      if (isDefaultQuery && !currentIdentity()) {
        const dbId = useDatabasesStore.getState().activeId;
        if (dbId) {
          void writeCache(cacheKey('atoms-default', dbId), {
            atoms,
            totalCount: result.total_count,
            nextCursor: result.next_cursor ?? null,
            nextCursorId: result.next_cursor_id ?? null,
          });
        }
      }
    } catch (error) {
      if (stillCurrent()) set({ error: String(error), isLoadingInitial: false });
    }
  },

  hydrateFromCache: async (dbId?: string | null) => {
    if (currentIdentity()) return;
    const resolvedDbId = dbId ?? useDatabasesStore.getState().activeId;
    if (!resolvedDbId) return;
    // Don't clobber an already-populated store — if the network fetch beat
    // us we leave its data alone.
    if (get().atoms.length > 0) return;
    const cached = await readCache<{
      atoms: AtomSummary[];
      totalCount: number;
      nextCursor: string | null;
      nextCursorId: string | null;
    }>(cacheKey('atoms-default', resolvedDbId));
    if (!cached) return;
    // Still don't clobber if someone raced us between the await and now.
    if (get().atoms.length > 0) return;
    set({
      atoms: cached.data.atoms,
      totalCount: cached.data.totalCount,
      currentOffset: cached.data.atoms.length,
      hasMore: cached.data.atoms.length < cached.data.totalCount,
      nextCursor: cached.data.nextCursor,
      nextCursorId: cached.data.nextCursorId,
      initialLoadComplete: true,
    });
  },

  fetchAtomsByTag: (tagId) => get().fetchAtoms(tagId),

  fetchNextPage: async () => {
    const { hasMore, isLoadingMore, atoms, currentTagFilter, nextCursor, nextCursorId, sourceFilter, sourceValue, sortBy, sortOrder } = get();
    if (!hasMore || isLoadingMore) return;
    const identity = useUIStore.getState().knowledgeSource === 'memories' ? currentIdentity() : null;

    set({ isLoadingMore: true });
    try {
      const args: Record<string, unknown> = {
        limit: PAGE_SIZE,
        offset: 0,
      };
      if (currentTagFilter) args.tagId = currentTagFilter;
      if (nextCursor && nextCursorId) {
        args.cursor = nextCursor;
        args.cursorId = nextCursorId;
      }
      if (sourceFilter !== 'all') args.source = sourceFilter;
      if (sourceValue) args.sourceValue = sourceValue;
      if (sortBy !== 'updated') args.sortBy = sortBy;
      if (sortOrder !== 'desc') args.sortOrder = sortOrder;

      const result = await getTransport().invoke<PaginatedAtoms>('list_atoms', args);
      set((state) => {
        if (identity) {
          const current = currentIdentity();
          if (current?.userId !== identity.userId || current.soulId !== identity.soulId
            || useUIStore.getState().knowledgeSource !== 'memories') return state;
          // A committed mutation can invalidate the page even if its cursor is reused.
          if (state.atoms !== atoms || state.currentTagFilter !== currentTagFilter) return { isLoadingMore: false };
        }
        const newAtoms = uniqueAtomsById([...state.atoms, ...result.atoms]);
        if (identity && !nextCursor) newAtoms.sort(compareMemoryRows);
        return {
          atoms: newAtoms,
          totalCount: result.total_count,
          currentOffset: newAtoms.length,
          hasMore: newAtoms.length < result.total_count,
          isLoadingMore: false,
          nextCursor: result.next_cursor ?? null,
          nextCursorId: result.next_cursor_id ?? null,
        };
      });
    } catch (error) {
      toast.error('Failed to load more atoms', { id: 'atoms-load-more-error', description: String(error) });
      set({ error: String(error), isLoadingMore: false });
    }
  },

  createAtom: async (content, sourceUrl, tagIds, publishedAt) => {
    const source = useUIStore.getState().knowledgeSource;
    const identity = source === 'memories' ? currentIdentity() : null;
    const version = memoryListVersion;
    set({ error: null });
    try {
      const transport = getTransport();
      const atom = await transport.invoke<AtomWithTags>('create_atom', {
        content,
        sourceUrl: sourceUrl || null,
        publishedAt,
        tagIds: tagIds || [],
      });
      if (identity) {
        const stillCurrent = () => {
          const current = currentIdentity();
          return getTransport() === transport && useUIStore.getState().knowledgeSource === source
            && current?.userId === identity.userId && current.soulId === identity.soulId;
        };
        if (!stillCurrent()) return null;
        if (version !== memoryListVersion && !get().atoms.some(row => row.id === atom.id)) {
          return reconcileMemoryCreation(atom.id, stillCurrent, get().applyMemoryCreation).catch(error => {
            toast.warning('Memory created, but its current state could not be checked', { description: String(error) });
            return null;
          });
        }
        get().applyMemoryCreation(atom);
        return atom;
      }
      if (useUIStore.getState().knowledgeSource !== source) return atom;
      const summary = toSummary(atom);
      // Prepend summary to list and bump total count
      set((state) => {
        const alreadyExists = state.atoms.some((existing) => existing.id === atom.id);
        return {
          atoms: upsertAtomSummary(state.atoms, summary, { prepend: true }),
          totalCount: alreadyExists ? state.totalCount : state.totalCount + 1,
        };
      });
      return atom;
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  updateAtom: async (id: string, content: string, sourceUrl?: string, tagIds?: string[]) => {
    set({ error: null });
    try {
      const atom = await getTransport().invoke<AtomWithTags>('update_atom', {
        id,
        content,
        sourceUrl: sourceUrl || null,
        tagIds: tagIds || [],
      });
      const summary = toSummary(atom);
      set((state) => ({
        atoms: state.atoms.map((a) => (a.id === id ? summary : a)),
      }));
      return atom;
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  /** Save content/metadata without triggering embedding or tagging pipeline.
   *  Used by auto-save during inline editing. */
  updateAtomContentOnly: async (id: string, content: string, sourceUrl?: string, tagIds?: string[], options?: { workspace?: boolean }) => {
    try {
      const atom = await getTransport().invoke<AtomWithTags>('update_atom_content_only', {
        id,
        content,
        sourceUrl: sourceUrl || null,
        tagIds: tagIds || [],
      }, options);
      const summary = toSummary(atom);
      set((state) => ({
        atoms: state.atoms.map((a) => (a.id === id ? summary : a)),
      }));
      return atom;
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  processAtomPipeline: async (atomId: string, options?: { workspace?: boolean }) => {
    try {
      await getTransport().invoke('process_atom_pipeline', { id: atomId }, options);
      set((state) => ({
        atoms: state.atoms.map((a) =>
          a.id === atomId
            ? { ...a, embedding_status: 'pending' as const, tagging_status: 'pending' as const }
            : a
        ),
      }));
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  deleteAtom: async (id: string, options?: { workspace?: boolean }) => {
    set({ error: null });
    try {
      await getTransport().invoke('delete_atom', { id }, options);
      useCanvasStore.getState().invalidateCanvasData();
      set((state) => ({
        atoms: state.atoms.filter((a) => a.id !== id),
        totalCount: Math.max(0, state.totalCount - 1),
      }));
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  clearError: () => set({ error: null }),

  // New methods
  updateAtomStatus: (atomId: string, status: string) => {
    set((state) => ({
      atoms: state.atoms.map((a) =>
        a.id === atomId
          ? { ...a, embedding_status: status as AtomSummary['embedding_status'] }
          : a
      ),
    }));
  },

  batchUpdateAtomStatuses: (updates: Array<{atomId: string, status: string}>) => {
    if (updates.length === 0) return;
    const updateMap = new Map(updates.map(u => [u.atomId, u.status]));
    set((state) => ({
      atoms: state.atoms.map((a) => {
        const newStatus = updateMap.get(a.id);
        return newStatus
          ? { ...a, embedding_status: newStatus as AtomSummary['embedding_status'] }
          : a;
      }),
    }));
  },

  updateTaggingStatus: (atomId: string, status: string) => {
    set((state) => ({
      atoms: state.atoms.map((a) =>
        a.id === atomId
          ? { ...a, tagging_status: status as AtomSummary['tagging_status'] }
          : a
      ),
    }));
  },

  addAtom: (atom: AtomWithTags) => {
    const summary = toSummary(atom);
    set((state) => {
      const alreadyExists = state.atoms.some((existing) => existing.id === atom.id);
      return {
        atoms: upsertAtomSummary(state.atoms, summary, { prepend: true }),
        totalCount: alreadyExists ? state.totalCount : state.totalCount + 1,
        ...(atom.id.startsWith('category:') && state.nextCursorId === atom.id
          && state.nextCursor !== atom.updated_at && { nextCursor: null, nextCursorId: null }),
      };
    });
  },

  applyMemoryEdit: (atom) => {
    invalidateMemoryList();
    set(state => state.initialLoadComplete ? updateMemoryPage(state, atom) : state);
  },

  applyMemoryCreation: (atom) => {
    const state = get();
    if (state.atoms.some(row => row.id === atom.id)) return;
    const page = updateMemoryPage(state, atom);
    if (page === state) return;
    invalidateMemoryList();
    const totalCount = state.totalCount + 1;
    set({ ...page, totalCount, hasMore: page.atoms.length < totalCount });
  },

  applyMemoryMembership: (change) => {
    const { category, memory_id: id, summaries_revision } = change;
    const dossier = dossierAtom(change);
    if (!id || !dossier || !category?.members) return;
    const activeIds = new Set(category.members.filter(member => member.status === 'Active').map(member => member.id));
    const attached = activeIds.has(id);
    const tag = { id: category.id, name: category.label, created_at: category.created_at, parent_id: null };
    const identity = currentIdentity();
    const key = JSON.stringify([identity?.userId, identity?.soulId, category.id]);
    const updateTag = <T extends AtomSummary>(row: T): T => {
      if (!row.id.startsWith('memory:')) return row;
      const existing = row.tags.find(tag => tag.id === category.id);
      const member = activeIds.has(row.id);
      if (member ? existing?.name === tag.name : !existing) return row;
      const tags = row.tags.filter(existing => existing.id !== tag.id);
      if (member) tags.push(tag);
      return { ...row, tags };
    };
    set(state => {
      const prior = state.atoms.find(row => row.id === category.id);
      if ((state.membershipRevisions.get(key) ?? -1) >= summaries_revision
        || (prior?.summaries_revision ?? 0) > summaries_revision) return state;
      const filtered = state.initialLoadComplete && state.currentTagFilter != null
        && state.currentTagFilter.replace(/^category:/, '') === category.id.replace(/^category:/, '');
      const atoms = (filtered ? state.atoms.filter(row => !row.id.startsWith('memory:') || activeIds.has(row.id))
        : state.atoms).map(row => row === prior ? toSummary(dossier) : updateTag(row));
      if (prior) atoms.sort(compareMemoryRows);
      // The memU category query contains the dossier itself and its active members.
      const totalCount = filtered ? activeIds.size + 1 : state.totalCount;
      const rewind = (filtered && ((attached && !atoms.some(row => row.id === id))
        || (state.nextCursorId?.startsWith('memory:') && !activeIds.has(state.nextCursorId))))
        || (state.nextCursorId === category.id && state.nextCursor !== category.updated_at);
      return {
        // A complete membership snapshot also covers events for other members of this dossier.
        membershipRevisions: new Map(state.membershipRevisions).set(key, summaries_revision),
        atoms, totalCount, currentOffset: atoms.length, hasMore: atoms.length < totalCount,
        semanticSearchResults: state.semanticSearchResults?.map(updateTag) ?? null,
        ...(rewind && { nextCursor: null, nextCursorId: null }),
      };
    });
  },

  search: async (query: string) => {
    const { searchMode } = get();
    set({ isSearching: true, error: null, semanticSearchQuery: query });
    try {
      let results: SemanticSearchResult[];

      switch (searchMode) {
        case 'keyword':
          results = await getTransport().invoke<SemanticSearchResult[]>('search_atoms_keyword', {
            query,
            limit: 20,
          });
          break;
        case 'semantic':
          results = await getTransport().invoke<SemanticSearchResult[]>('search_atoms_semantic', {
            query,
            limit: 20,
            threshold: 0.4,
          });
          break;
        case 'hybrid':
        default:
          results = await getTransport().invoke<SemanticSearchResult[]>('search_atoms_hybrid', {
            query,
            limit: 20,
            threshold: 0.4,
          });
          break;
      }

      set({ semanticSearchResults: results, isSearching: false });
    } catch (error) {
      toast.error('Search failed', { id: 'atoms-search-error', description: String(error) });
      set({ error: String(error), isSearching: false });
    }
  },

  clearSemanticSearch: () => {
    set({
      semanticSearchResults: null,
      semanticSearchQuery: '',
    });
  },

  setSemanticSearchQuery: (query: string) => {
    set({ semanticSearchQuery: query });
  },

  setSearchMode: (mode: SearchMode) => {
    set({ searchMode: mode });
  },

  retryEmbedding: async (atomId: string, options) => {
    set({ error: null });
    try {
      await getTransport().invoke('retry_embedding', { atomId }, options);
      // Update the atom status to 'pending' optimistically
      set((state) => ({
        atoms: state.atoms.map((a) =>
          a.id === atomId ? { ...a, embedding_status: 'pending' as const } : a
        ),
      }));
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  retryTagging: async (atomId: string, options) => {
    set({ error: null });
    try {
      await getTransport().invoke('retry_tagging', { atomId }, options);
      set((state) => ({
        atoms: state.atoms.map((a) =>
          a.id === atomId ? { ...a, tagging_status: 'pending' as const } : a
        ),
      }));
    } catch (error) {
      set({ error: String(error) });
      throw error;
    }
  },

  // Filter & sort methods
  setSourceFilter: (filter: SourceFilterType) => {
    set({ sourceFilter: filter, nextCursor: null, nextCursorId: null });
    // If switching away from a specific source value, clear it
    if (filter !== 'external') set({ sourceValue: null });
    const { currentTagFilter } = get();
    if (currentTagFilter) {
      get().fetchAtomsByTag(currentTagFilter);
    } else {
      get().fetchAtoms();
    }
  },

  setSourceValue: (value: string | null) => {
    set({ sourceValue: value, sourceFilter: value ? 'external' : 'all', nextCursor: null, nextCursorId: null });
    const { currentTagFilter } = get();
    if (currentTagFilter) {
      get().fetchAtomsByTag(currentTagFilter);
    } else {
      get().fetchAtoms();
    }
  },

  setSortBy: (field: SortField) => {
    set({ sortBy: field, nextCursor: null, nextCursorId: null });
    const { currentTagFilter } = get();
    if (currentTagFilter) {
      get().fetchAtomsByTag(currentTagFilter);
    } else {
      get().fetchAtoms();
    }
  },

  setSortOrder: (order: SortOrder) => {
    set({ sortOrder: order, nextCursor: null, nextCursorId: null });
    const { currentTagFilter } = get();
    if (currentTagFilter) {
      get().fetchAtomsByTag(currentTagFilter);
    } else {
      get().fetchAtoms();
    }
  },

  fetchSources: async () => {
    try {
      const sources = await getTransport().invoke<SourceInfo[]>('get_source_list', {});
      set({ availableSources: sources });
    } catch (error) {
      console.error('Failed to fetch sources:', error);
      toast.error('Failed to load sources', { id: 'atoms-sources-error', description: String(error) });
    }
  },

  hasActiveFilters: () => {
    const { sourceFilter, sourceValue, sortBy, sortOrder } = get();
    return sourceFilter !== 'all' || sourceValue !== null || sortBy !== 'updated' || sortOrder !== 'desc';
  },

  clearFilters: () => {
    set({
      sourceFilter: 'all',
      sourceValue: null,
      sortBy: 'updated',
      sortOrder: 'desc',
      nextCursor: null,
      nextCursorId: null,
    });
    const { currentTagFilter } = get();
    if (currentTagFilter) {
      get().fetchAtomsByTag(currentTagFilter);
    } else {
      get().fetchAtoms();
    }
  },

  reset: () => set({
    atoms: [],
    totalCount: 0,
    currentOffset: 0,
    hasMore: true,
    currentTagFilter: null,
    isLoadingInitial: false,
    isLoadingMore: false,
    error: null,
    nextCursor: null,
    nextCursorId: null,
    initialLoadComplete: false,
    membershipRevisions: new Map(),
    searchMode: 'hybrid',
    semanticSearchQuery: '',
    semanticSearchResults: null,
    isSearching: false,
    sourceFilter: 'all',
    sourceValue: null,
    sortBy: 'updated',
    sortOrder: 'desc',
    availableSources: [],
  }),
}));
