<script lang="ts">
  import { deleteBook, problemOf, say, type Book, type Library } from './api';
  import { size } from './format';
  import { Uploads } from './uploads.svelte';
  import UploadRow from './UploadRow.svelte';

  let { lib, reload }: { lib: Library; reload: () => Promise<void> } = $props();

  const uploads = new Uploads(
    (name) => lib.books.some((b) => b.file.toLowerCase() === name.toLowerCase()),
    () => reload(),
  );
  const sending = $derived(uploads.list.some((u) => u.state === 'sending' || u.state === 'waiting'));

  let over = $state(false);
  let picker: HTMLInputElement;

  function drop(e: DragEvent) {
    e.preventDefault();
    over = false;
    uploads.add(e.dataTransfer?.files ?? []);
  }

  function pick() {
    uploads.add(picker.files ?? []);
    picker.value = ''; // so the same file can be picked again
  }

  let dialog: HTMLDialogElement;
  let going = $state.raw<Book | null>(null);
  let deleting = $state(false);
  let error = $state('');

  function askDelete(b: Book) {
    going = b;
    error = '';
    dialog.showModal();
  }

  async function confirmDelete() {
    if (!going) return;
    deleting = true;
    try {
      await deleteBook(going.file);
      dialog.close();
    } catch (e) {
      error = say(problemOf(e));
    }
    deleting = false;
    await reload();
  }

  const status = (b: Book) =>
    b.problem ? 'Can’t be read' : b.reading ? 'Open on the reader' : b.percent === null ? '' : b.percent >= 100 ? 'Finished' : `${b.percent}% read`;
</script>

<!-- A file dropped beside the box is still for the reader, not to open here. -->
<svelte:window
  ondragover={(e) => {
    e.preventDefault();
    over = true;
  }}
  ondragleave={(e) => e.relatedTarget === null && (over = false)}
  ondrop={drop}
  onbeforeunload={(e) => sending && e.preventDefault()}
/>

<section class={['drop', { over }]}>
  <p>Drop books anywhere on this page, or</p>
  <button class="main" onclick={() => picker.click()}>Choose books</button>
  <input bind:this={picker} type="file" accept=".epub,.txt" multiple hidden onchange={pick} />
  <p class="soft">EPUB or plain text{lib.free === null ? '' : ` · ${size(lib.free)} free`}</p>
</section>

{#if uploads.list.length}
  <ul class="uploads" aria-label="Sending">
    {#each uploads.list as u (u)}
      <UploadRow {u} {uploads} />
    {/each}
  </ul>
{/if}

<h2>{lib.books.length} {lib.books.length === 1 ? 'book' : 'books'}</h2>
<ul class="books">
  {#each lib.books as b (b.file)}
    <li>
      <div class="cover">
        {#if b.cover}
          <img src={b.cover} alt="" loading="lazy" />
        {:else}
          <span>{b.title}</span>
        {/if}
      </div>
      <div class="about">
        <strong title={b.title}>{b.title}</strong>
        {#if b.author}<span class="soft">{b.author}</span>{/if}
        <span class={['soft', 'status', { bad: b.problem }]} title={b.problem}>{status(b)}</span>
        <button disabled={b.reading} aria-label="Delete {b.title}" onclick={() => askDelete(b)}>Delete</button>
      </div>
    </li>
  {/each}
</ul>

<dialog bind:this={dialog} aria-labelledby="delete-title">
  <h2 id="delete-title">Delete “{going?.title}”?</h2>
  <p>It’s removed from the reader’s card. Your place and bookmarks are kept in case you send it again.</p>
  <p class="bad" role="alert">{error}</p>
  <div>
    <button onclick={() => dialog.close()}>Cancel</button>
    <button class="bad" disabled={deleting} onclick={confirmDelete}>Delete</button>
  </div>
</dialog>

<style>
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .soft {
    color: var(--soft);
    font-size: 0.875rem;
  }
  .bad {
    color: var(--bad);
  }
  .drop {
    display: grid;
    justify-items: center;
    gap: 0.5rem;
    padding: 1.5rem 1rem;
    border: 2px dashed var(--line);
    border-radius: 0.75rem;
    text-align: center;
  }
  .over {
    border-color: var(--accent);
    background: var(--card);
  }
  .uploads {
    margin-top: 1rem;
  }
  h2 {
    margin: 2rem 0 0.75rem;
    font-size: 1.125rem;
  }
  .books {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(18rem, 1fr));
    gap: 1rem;
  }
  li {
    display: flex;
    gap: 1rem;
    min-width: 0;
    padding: 0.75rem;
    border: 1px solid var(--line);
    border-radius: 0.75rem;
    background: var(--card);
  }
  .cover {
    flex: none;
    display: grid;
    place-items: center;
    width: 5rem;
    height: 7.5rem;
    overflow: hidden;
    border-radius: 0.25rem;
    background: var(--paper);
    font: 0.75rem/1.3 Georgia, serif;
    text-align: center;
  }
  img {
    width: 100%;
    height: 100%;
    object-fit: contain;
  }
  .about {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
    line-height: 1.35;
  }
  strong {
    display: -webkit-box;
    overflow: hidden;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
  }
  .status {
    margin-bottom: 0.5rem;
  }
  .about button {
    align-self: start;
    margin-top: auto;
  }
  dialog {
    max-width: 26rem;
    padding: 1.5rem;
    border: 1px solid var(--line);
    border-radius: 0.75rem;
    background: var(--card);
    color: var(--ink);
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.5);
  }
  dialog h2 {
    margin-top: 0;
  }
  dialog div {
    display: flex;
    justify-content: end;
    gap: 0.5rem;
    margin-top: 1rem;
  }
</style>
