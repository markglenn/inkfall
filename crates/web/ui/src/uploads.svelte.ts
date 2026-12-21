import { Failed, problemOf, say, sendBook } from './api';

type State = 'asking' | 'waiting' | 'sending' | 'done' | 'failed';

export class Upload {
  state = $state<State>('waiting');
  sent = $state(0);
  error = $state('');
  /** Sending it again could work. */
  again = $state(true);
  readonly stop = new AbortController();

  constructor(
    readonly name: string,
    readonly data: File,
  ) {}
}

/** A name the card can have: FAT forbids some characters. */
function cardName(name: string): string {
  return name
    .normalize('NFC')
    .replace(/[\\/:*?"<>|\x00-\x1f\x7f]/g, '_')
    .replace(/^[. ]+/, '');
}

/** The books being sent, one at a time: the reader takes no more. */
export class Uploads {
  list = $state<Upload[]>([]);
  #sending = false;

  /** `have`: is there a book of this name? `changed`: one has arrived. */
  constructor(
    private readonly have: (name: string) => boolean,
    private readonly changed: () => Promise<void>,
  ) {}

  add(files: Iterable<File>) {
    for (const f of files) {
      const u = new Upload(cardName(f.name), f);
      if (!/\.(epub|txt)$/i.test(u.name)) {
        u.state = 'failed';
        u.error = say('name');
        u.again = false;
      } else if (this.have(u.name)) {
        u.state = 'asking';
      }
      this.list.push(u);
    }
    void this.#next();
  }

  replace(u: Upload) {
    u.state = 'waiting';
    void this.#next();
  }

  retry(u: Upload) {
    this.remove(u);
    this.add([u.data]);
  }

  /** Take it off the list, stopping it if it's on its way. */
  remove(u: Upload) {
    this.list = this.list.filter((x) => x !== u);
    u.stop.abort();
  }

  async #next() {
    if (this.#sending) return;
    this.#sending = true;
    let u: Upload | undefined;
    while ((u = this.list.find((x) => x.state === 'waiting'))) {
      const now = u;
      now.state = 'sending';
      try {
        // An empty file can't be a book, and some folders look like one.
        if (now.data.size === 0) throw new Failed('size');
        await sendBook(now.name, now.data, (n) => (now.sent = n), now.stop.signal);
        now.state = 'done';
        await this.changed();
      } catch (e) {
        now.state = 'failed';
        now.error = say(problemOf(e));
        // Cancelled: the reader needs a moment to notice, before it takes
        // the next one. It may have been too late, too, and the book there.
        if (now.stop.signal.aborted) {
          await new Promise((r) => setTimeout(r, 1000));
          await this.changed();
        }
      }
    }
    this.#sending = false;
  }
}
