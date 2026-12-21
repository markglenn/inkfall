<script lang="ts">
  import { size } from './format';
  import type { Upload, Uploads } from './uploads.svelte';

  let { u, uploads }: { u: Upload; uploads: Uploads } = $props();
</script>

<li>
  <div class="what">
    <span>{u.name}</span>
    {#if u.state === 'sending'}
      <progress max={u.data.size} value={u.sent} aria-label="Sending {u.name}"></progress>
      <!-- All sent: the reader is taking it in. -->
      <small>{u.sent < u.data.size ? `${size(u.sent)} of ${size(u.data.size)}` : 'Adding to the library…'}</small>
    {:else if u.state === 'waiting'}
      <small>Waiting</small>
    {:else if u.state === 'asking'}
      <small>Already on the reader. Replace it?</small>
    {:else if u.state === 'done'}
      <small role="status">Sent</small>
    {:else}
      <small class="bad" role="alert">{u.error}</small>
    {/if}
  </div>
  {#if u.state === 'asking'}
    <button onclick={() => uploads.replace(u)}>Replace</button>
  {:else if u.state === 'failed' && u.again}
    <button onclick={() => uploads.retry(u)}>Try again</button>
  {/if}
  <button onclick={() => uploads.remove(u)}>
    {u.state === 'done' || u.state === 'failed' ? 'Dismiss' : u.state === 'asking' ? 'Skip' : 'Cancel'}
  </button>
</li>

<style>
  li {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.5rem 0;
    border-bottom: 1px solid var(--line);
  }
  .what {
    display: grid;
    flex: 1;
    min-width: 0;
  }
  progress {
    width: 100%;
    accent-color: var(--accent);
  }
  small {
    color: var(--soft);
  }
  .bad {
    color: var(--bad);
  }
</style>
