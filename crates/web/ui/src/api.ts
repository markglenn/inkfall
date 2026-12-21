// The reader's API (crates/web/src/lib.rs). Its types are written from the
// Rust ones by `cargo test -p inkfall-web`.
import type { ApiError } from './bindings/ApiError';
import type { Book } from './bindings/Book';
import type { ErrorCode } from './bindings/ErrorCode';
import type { Library } from './bindings/Library';
import type { SignIn } from './bindings/SignIn';

export type { Book, Library };

/** `offline`: no answer from the reader. */
export type Problem = ErrorCode | 'offline';

export class Failed extends Error {
  constructor(readonly problem: Problem) {
    super(problem);
  }
}

export function problemOf(e: unknown): Problem {
  return e instanceof Failed ? e.problem : 'offline';
}

const words: Record<Problem, string> = {
  name: 'The reader can only take .epub and .txt files.',
  size: 'It didn’t arrive whole. Try again.',
  missing: 'That book is no longer on the reader.',
  busy: 'The reader is receiving another book. Try again in a moment.',
  reading: 'It’s open on the reader. Close it there first.',
  card: 'The reader couldn’t write to its card.',
  full: 'There isn’t enough room on the card.',
  'sign-in': 'Enter the reader’s code first.',
  code: 'That’s not the code. Check the reader and try again.',
  wait: 'Too many wrong codes. Wait half a minute, then try again.',
  request: 'The reader didn’t understand. Reload this page.',
  offline: 'The reader isn’t answering. Is it awake and on the same network?',
};

export const say = (p: Problem): string => words[p];

const bookPath = (file: string) => `/api/books/${encodeURIComponent(file)}`;

function failure(body: string): Failed {
  try {
    return new Failed((JSON.parse(body) as ApiError).error);
  } catch {
    return new Failed('offline');
  }
}

async function ask(path: string, init?: RequestInit): Promise<Response> {
  let r: Response;
  try {
    r = await fetch(path, { ...init, signal: AbortSignal.timeout(20_000) });
  } catch {
    throw new Failed('offline');
  }
  if (!r.ok) throw failure(await r.text());
  return r;
}

export async function library(): Promise<Library> {
  return (await ask('/api/books')).json();
}

export async function signIn(code: string): Promise<void> {
  const body: SignIn = { code };
  await ask('/api/session', { method: 'POST', body: JSON.stringify(body) });
}

export async function deleteBook(file: string): Promise<void> {
  await ask(bookPath(file), { method: 'DELETE' });
}

/** Send a book, saying how many bytes have gone (fetch can't). */
export function sendBook(name: string, data: File, sent: (bytes: number) => void, stop: AbortSignal): Promise<void> {
  return new Promise((done, fail) => {
    const x = new XMLHttpRequest();
    x.open('PUT', bookPath(name));
    x.upload.onprogress = (e) => sent(e.loaded);
    x.onload = () => (x.status < 300 ? done() : fail(failure(x.responseText)));
    x.onerror = x.onabort = () => fail(new Failed('offline'));
    stop.addEventListener('abort', () => x.abort());
    x.send(data);
  });
}
