<script lang="ts">
  import { problemOf, say, signIn } from './api';

  let { onsignedin }: { onsignedin: () => Promise<void> } = $props();

  let code = $state('');
  let error = $state('');
  let asking = $state(false);
  let input: HTMLInputElement;

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    asking = true;
    error = '';
    try {
      await signIn(code);
      await onsignedin();
    } catch (e) {
      error = say(problemOf(e));
      code = '';
      input.focus();
    }
    asking = false;
  }
</script>

<form onsubmit={submit}>
  <label for="code">Enter the 6-digit code the reader shows</label>
  <div>
    <!-- svelte-ignore a11y_autofocus (it's all there is on the page) -->
    <input
      id="code"
      bind:this={input}
      bind:value={code}
      inputmode="numeric"
      autocomplete="one-time-code"
      maxlength="6"
      pattern={'[0-9]{6}'}
      title="Six digits"
      required
      autofocus
    />
    <button class="main" disabled={asking}>Continue</button>
  </div>
  <p role="alert">{error}</p>
</form>

<style>
  div {
    display: flex;
    gap: 0.5rem;
    margin: 0.5rem 0;
  }
  input {
    width: 9rem;
    padding: 0.25rem 0.75rem;
    border: 1px solid var(--line);
    border-radius: 0.5rem;
    background: var(--card);
    font-size: 1.25rem;
    letter-spacing: 0.2em;
  }
  p {
    color: var(--bad);
  }
</style>
