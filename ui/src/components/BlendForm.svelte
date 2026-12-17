<script>
  import { toast } from '../lib/state.svelte.js';
  import { saveResource, removeResource, validName } from '../lib/resources.js';
  import Chips from './Chips.svelte';
  import Toggle from './Toggle.svelte';
  import ModelList from './ModelList.svelte';
  import ModelPick from './ModelPick.svelte';
  import FormActions from './FormActions.svelte';
  import Icon from './Icon.svelte';

  let { blend = null, taken = [], onsaved } = $props();
  const editing = !!blend;
  const s = blend?.spec ?? {};

  let name = $state(blend?.name ?? '');
  let enabled = $state(blend?.enabled ?? true);
  let mode = $state(s.mode ?? 'relay');
  let heads = $state([...(s.heads ?? [])]);
  let phrases = $state((s.refusal_phrases ?? []).join('\n'));
  let steps = $state((s.steps ?? [{ model: '', instruction: '' }, { model: '', instruction: '' }]).map((x) => ({ ...x })));
  let members = $state([...(s.members ?? [])]);
  let judge = $state(s.judge ?? '');
  let instruction = $state(s.instruction ?? '');
  // New blends spot refusals with an AI judge; older ones keep what they had.
  let check = $state(editing && !s.refusal_judge ? 'phrases' : 'ai');
  let refusalJudge = $state(s.refusal_judge ?? '');
  let saving = $state(false);
  let error = $state('');

  const nameOk = $derived(validName(name) && (editing || !taken.includes(name)));
  const judgeOk = $derived(mode === 'chain' || check === 'phrases' || !!refusalJudge.trim());
  const valid = $derived(
    nameOk &&
      judgeOk &&
      (mode === 'relay'
        ? heads.length >= 2
        : mode === 'chain'
          ? steps.length >= 2 && steps.every((x) => x.model.trim())
          : members.length >= 2 && !!judge.trim())
  );

  function spec() {
    if (mode === 'chain')
      return { mode, steps: steps.map((x) => ({ model: x.model.trim(), instruction: x.instruction.trim() })) };
    const refusals = {
      refusal_phrases: phrases.split('\n').map((p) => p.trim()).filter(Boolean),
      ...(check === 'ai' ? { refusal_judge: refusalJudge.trim() } : {})
    };
    if (mode === 'relay') return { mode, heads, ...refusals };
    return { mode, members, judge: judge.trim(), instruction: instruction.trim(), ...refusals };
  }

  async function save() {
    saving = true;
    error = '';
    try {
      await saveResource('blend', name, spec(), {}, enabled);
      toast(`Saved ${name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    } finally {
      saving = false;
    }
  }
  async function remove() {
    try {
      await removeResource('blend', blend.name);
      toast(`Removed ${blend.name}`);
      onsaved?.();
    } catch (e) {
      error = e.message;
    }
  }
</script>

<div class="stack">
  {#if editing}
    <div class="onoff">
      <div><strong>Blend works</strong><p class="muted small">Off: apps asking for {blend.name} get “not found”.</p></div>
      <Toggle checked={enabled} label="Blend works" onchange={(v) => (enabled = v)} />
    </div>
  {:else}
    <label class="field">
      <span>Name</span>
      <input class="input mono" bind:value={name} placeholder="brave" autocomplete="off" spellcheck="false" />
      <small>Apps use this as the model name.</small>
      {#if name && !nameOk}<small class="err">{taken.includes(name) ? 'That name is taken.' : 'Use letters, digits, “.”, “-” or “_”.'}</small>{/if}
    </label>
  {/if}

  <div class="field">
    <span>How the models work together</span>
    <Chips label="Kind" bind:value={mode} options={[
      { value: 'relay', label: 'Relay' }, { value: 'chain', label: 'Chain' }, { value: 'council', label: 'Council' }]} />
    <small>
      {#if mode === 'relay'}Ask the first model. If it refuses or fails, the next one answers.
      {:else if mode === 'chain'}Each model works on the one before: draft, then improve.
      {:else}Several models answer at once; a judge writes the final answer.{/if}
    </small>
  </div>

  {#if mode === 'relay'}
    <div class="field">
      <span>Models, in order</span>
      <ModelList bind:value={heads} exclude={[name]} />
    </div>
    {@render refusals()}
  {:else if mode === 'chain'}
    <div class="field">
      <span>Steps</span>
      <ol class="steps">
        {#each steps as step, i (i)}
          <li class="card step">
            <div class="stephead">
              <span class="n">{i + 1}</span>
              <strong>{i === 0 ? 'First draft' : i === steps.length - 1 ? 'Final pass' : 'Next pass'}</strong>
              <span class="spacer"></span>
              {#if steps.length > 2}
                <button type="button" class="mini" aria-label="Remove step {i + 1}" onclick={() => (steps = steps.filter((_, j) => j !== i))}><Icon name="x" size={16} /></button>
              {/if}
            </div>
            <ModelPick bind:value={step.model} label="Model for step {i + 1}" exclude={[name]} />
            <textarea class="input" rows="2" bind:value={step.instruction} aria-label="Instruction for step {i + 1}"
              placeholder={i === 0 ? 'Optional: how to write the first draft' : 'Optional: how to improve it (default: fix mistakes, fill gaps)'}></textarea>
          </li>
        {/each}
      </ol>
      <button type="button" class="btn" onclick={() => (steps = [...steps, { model: '', instruction: '' }])}><Icon name="plus" size={16} />Add a step</button>
    </div>
  {:else}
    <div class="field">
      <span>Members</span>
      <small>They all answer the same question at the same time.</small>
      <ModelList bind:value={members} exclude={[name]} numbered={false} />
    </div>
    <div class="field">
      <span>Judge</span>
      <small>Reads every answer and writes the one the app gets.</small>
      <ModelPick bind:value={judge} label="Judge" exclude={[name]} />
    </div>
    <label class="field">
      <span>Judge’s instructions</span>
      <textarea class="input" rows="2" bind:value={instruction} placeholder="Optional. Default: keep what is right, fix what is wrong."></textarea>
    </label>
    {@render refusals()}
  {/if}

  {#snippet refusals()}
    <div class="field">
      <span>Spotting a refusal</span>
      <Chips label="Spotting a refusal" bind:value={check} options={[
        { value: 'ai', label: 'AI judge' }, { value: 'phrases', label: 'Phrases only' }]} />
      <small>
        {#if check === 'ai'}A small model reads short or hesitant answers and decides if the model said no. Known phrases are still checked first, for free.
        {:else}Only known ways of saying no count. Fast and free, but polite or unusual refusals slip through.{/if}
      </small>
    </div>
    {#if check === 'ai'}
      <div class="field">
        <span>Judge model</span>
        <ModelPick bind:value={refusalJudge} label="Refusal judge" exclude={[name]} />
        <small>Pick a small, fast one: it answers one word. If it fails or takes over 5 s, the phrases decide.</small>
      </div>
    {/if}
    <label class="field">
      <span>Also count these as a refusal</span>
      <textarea class="input" rows="3" bind:value={phrases} placeholder={'One phrase per line, like\nI can’t do that'}></textarea>
      <small>Common ways of saying no are already known. Add your own if a model words it differently.</small>
    </label>
    <p class="note muted small">A refusal that is about minors is never passed on to the next model. The blend stops there.</p>
  {/snippet}

  <FormActions {editing} {saving} {valid} {error} createLabel="Create blend" onsave={save} onremove={remove} />
</div>

<style>
  .onoff {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 16px;
    background: var(--surface);
    border-radius: var(--r-md);
  }
  .small {
    font-size: 13px;
  }
  .note {
    margin: -4px 0 0;
  }
  textarea.input {
    resize: vertical;
    font: inherit;
    line-height: 1.45;
  }
  .steps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 10px;
  }
  .step {
    padding: 14px;
    display: grid;
    gap: 10px;
  }
  .stephead {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .spacer {
    flex: 1;
  }
  .n {
    width: 24px;
    height: 24px;
    border-radius: 50%;
    background: var(--jade-soft);
    color: var(--jade);
    display: grid;
    place-items: center;
    font: 700 12.5px var(--body);
  }
  .mini {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    border: 0;
    background: none;
    display: grid;
    place-items: center;
    color: var(--muted);
  }
  .mini:hover {
    background: var(--sunk);
    color: var(--ink);
  }
</style>
