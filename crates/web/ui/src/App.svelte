<script lang="ts">
  import { library, problemOf, say, type Library } from './api';
  import Books from './Books.svelte';
  import SignIn from './SignIn.svelte';

  let view = $state<'loading' | 'sign-in' | 'ready' | 'offline'>('loading');
  let lib = $state.raw<Library>({ free: null, books: [] });
  let error = $state('');

  async function load() {
    try {
      lib = await library();
      view = 'ready';
      error = '';
    } catch (e) {
      const p = problemOf(e);
      error = say(p);
      // Keep showing the books if there are any: it may be a hiccup.
      if (p === 'sign-in') view = 'sign-in';
      else if (view !== 'ready') view = 'offline';
    }
  }

  void load();
</script>

<!-- What's on the card may have changed while the page was away. -->
<svelte:document onvisibilitychange={() => !document.hidden && view === 'ready' && load()} />

<main>
  <h1>Inkfall</h1>
  {#if view === 'sign-in'}
    <SignIn onsignedin={load} />
  {:else if view === 'ready'}
    {#if error}
      <p class="error" role="alert">{error} <button onclick={load}>Try again</button></p>
    {/if}
    <Books {lib} reload={load} />
  {:else if view === 'offline'}
    <p class="error" role="alert">{error}</p>
    <button class="main" onclick={load}>Try again</button>
  {:else}
    <p>Loading…</p>
  {/if}
</main>

<style>
  main {
    max-width: 60rem;
    margin: 0 auto;
    padding: 1.5rem 1rem 4rem;
  }
  h1 {
    margin-bottom: 1rem;
    font: 600 1.75rem/1.2 Georgia, serif;
  }
  .error {
    margin-bottom: 1rem;
    color: var(--bad);
  }
</style>
