import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { ChatCitation, ChatMessageWithContext } from '../../stores/chat';
import { ChatMessage } from './ChatMessage';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

vi.mock('../../stores/atoms', () => ({ useAtomsStore: () => [] }));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function citation(citation_index: number, atom_id: string, memory_ref: number | null = null): ChatCitation {
  return {
    id: String(citation_index), message_id: 'answer', citation_index, atom_id,
    memory_ref,
    chunk_index: null, excerpt: 'Source text', relevance_score: null,
  };
}

function render(content: string, citations: ChatCitation[]) {
  const onViewAtom = vi.fn();
  const message: ChatMessageWithContext = {
    id: 'answer', conversation_id: 'example', role: 'assistant', content,
    created_at: '', message_index: 1, tool_calls: [], citations,
  };
  act(() => root.render(<ChatMessage message={message} onViewAtom={onViewAtom} />));
  return onViewAtom;
}

function buttons(selector: string) {
  return Array.from(container.querySelectorAll<HTMLButtonElement>(selector));
}

it('links only issued markers and opens the canonical atom from inline and Sources', () => {
  const onViewAtom = render('Memory [M42], local [42], invented [M99], wrong kind [1].', [
    citation(1, 'canonical-memory-id', 42), citation(42, 'local-atom-id'),
  ]);
  const inline = buttons('sup button');
  const sources = buttons('button[title="Source text"]');
  expect(inline.map(button => button.textContent)).toEqual(['[M42]', '[42]']);
  expect(sources.map(button => button.textContent)).toEqual(['[M42]', '[42]']);
  expect(container.textContent).toContain('invented [M99], wrong kind [1]');

  for (const selector of ['sup button', 'button[title="Source text"]']) {
    for (const [index, label, atomId] of [[0, 'M42', 'canonical-memory-id'], [1, '42', 'local-atom-id']] as const) {
      act(() => buttons(selector)[index].click());
      const popover = document.querySelector('[data-modal="true"]');
      expect(popover?.querySelector('span')?.textContent).toBe(label);
      act(() => popover!.querySelector('button')!.click());
      expect(onViewAtom).toHaveBeenLastCalledWith(atomId, 'Source text');
    }
  }
});

it('uses the latest excerpt from the same reply for both the inline marker and Sources', () => {
  const onViewAtom = render('Memory [M42].', [
    { ...citation(1, 'memory:atlas', 42), excerpt: 'kind: memory' },
    { ...citation(2, 'memory:atlas', 42), excerpt: 'The atlas lists the tides.' },
  ]);
  expect(buttons('button[title="kind: memory"]')).toHaveLength(0);
  for (const selector of ['sup button', 'button[title="The atlas lists the tides."]']) {
    act(() => buttons(selector)[0].click());
    const preview = document.querySelector('[data-modal="true"]')!;
    expect(preview.textContent).toContain('The atlas lists the tides.');
    act(() => preview.querySelector('button')!.click());
    expect(onViewAtom).toHaveBeenLastCalledWith('memory:atlas', 'The atlas lists the tides.');
  }
});

it('deduplicates Sources by memory marker and atom ID without merging numbered sources', () => {
  render('Answer [M42] [1] [2].', [
    citation(3, 'memory-id', 42), citation(4, 'memory-id', 42),
    citation(5, 'other-memory-id', 42),
    citation(1, 'local-id'), citation(2, 'local-id'),
  ]);
  expect(buttons('button[title="Source text"]').map(button => button.textContent))
    .toEqual(['[M42]', '[M42]', '[1]', '[2]']);
});

it('keeps standalone numeric citations and does not infer memory references', () => {
  render('Local [1], not a memory [M1].', [citation(1, 'local-id')]);
  expect(buttons('sup button').map(button => button.textContent)).toEqual(['[1]']);
  expect(buttons('button[title="Source text"]').map(button => button.textContent)).toEqual(['[1]']);
  expect(container.textContent).toContain('[M1]');
});
