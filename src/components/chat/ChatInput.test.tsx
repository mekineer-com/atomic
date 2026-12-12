import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { ChatInput } from './ChatInput';

it('shrinks a cleared draft and resizes it when restored', () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  const render = (value: string) => act(() => root.render(
    <ChatInput value={value} onChange={vi.fn()} onKeyDown={vi.fn()} onSend={vi.fn()} />,
  ));
  try {
    render('');
    const field = container.querySelector('textarea')!;
    const emptyHeight = field.style.height;
    Object.defineProperty(field, 'scrollHeight', { get: () => field.value ? 160 : 44 });
    const draft = 'First line\nSecond line\nThird line';
    render(draft);
    act(() => field.dispatchEvent(new Event('input', { bubbles: true })));
    expect(field.style.height).toBe('160px');
    render('');
    expect(field.style.height).toBe(emptyHeight);
    render(draft);
    expect(field.style.height).toBe('160px');
  } finally {
    act(() => root.unmount());
    vi.unstubAllGlobals();
  }
});
