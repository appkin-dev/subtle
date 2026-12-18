"use strict";

/* The two drafts stay in the window. Only preferences go through settings. */
{
  const draft = $("#dictation-try"), result = $("#rewritten"), run = $("#rewrite");
  const target = $("#writing-target"), style = $("#writing-style"), instructions = $("#writing-instructions");
  const message = $("#writing-message");
  let busy = false, saving = Promise.resolve();

  function controls() {
    const tooLong = Array.from(draft.value).length > 4000;
    run.disabled = busy || tooLong || !draft.value.trim() || S.settings.llm_provider === "none";
    run.textContent = busy ? "Working…" : style.value === "translate" ? "Translate" : "Rewrite";
    $("#writing-copy").disabled = !result.value.trim();
    $("#draft-copy").disabled = !draft.value.trim();
    $("#writing-clear").disabled = busy || !(draft.value || result.value);
    for (const field of [target, style, instructions, result]) field.disabled = busy;
    for (const b of document.querySelectorAll("[data-insert]")) b.disabled = busy;
    style.querySelector('[value="translate"]').disabled = !target.value;
    if (tooLong) message.textContent = "Work with up to 4,000 characters at a time.";
  }

  RENDER.writing = () => {
    const s = S.settings;
    if (!target.options.length) {
      options(target, [["", "Original language"], ...byName(S.languages.target)], s.writing_target);
      style.value = s.writing_style;
      instructions.value = s.writing_instructions;
    }
    $("#writing-info").textContent = s.llm_provider === "none"
      ? "Choose a language model in Settings to rewrite a draft."
      : `${s.llm_provider === "local" ? "Runs on this computer" : "Sends the draft to " + S.status.llm_api}. Drafts stay in this window. Voice history follows Settings.`;
    controls();
  };
  if (S.settings.writing_style) mark("writing");  // the state may arrive before this script

  function resetResult() {
    message.textContent = "";
    result.value = "";
    $("#writing-result").hidden = true;
    controls();
  }

  function preferences() {
    if (!target.value && style.value === "translate") style.value = "polish";
    const changes = { writing_target: nullable(target.value), writing_style: style.value, writing_instructions: instructions.value };
    saving = saving.catch(() => {}).then(() => api("settings", { changes }));
    saving.catch((err) => { message.textContent = err.message; });
    controls();
  }
  for (const field of [target, style, instructions]) field.addEventListener("change", preferences);

  $("#voice-options").onclick = (e) => {
    const fields = $("#voice-fields");
    fields.hidden = !fields.hidden;
    e.currentTarget.setAttribute("aria-expanded", String(!fields.hidden));
  };
  $("#dictation-list").addEventListener("click", (e) => {
    const button = e.target.closest("[data-insert]");
    if (!button || busy) return;
    const item = S.dictation[button.dataset.insert];
    const text = item?.text || item?.heard || item?.typed;
    if (!text) return;
    const before = draft.value.slice(0, draft.selectionStart), after = draft.value.slice(draft.selectionEnd);
    const insert = (/\S$/.test(before) ? " " : "") + text + (/^\S/.test(after) ? " " : "");
    draft.setRangeText(insert, draft.selectionStart, draft.selectionEnd, "end");
    resetResult();
    draft.focus();
    draft.scrollIntoView({ block: "nearest" });
  });
  $("#draft-copy").onclick = attempt(() => copyText(draft.value));
  $("#writing-clear").onclick = () => { draft.value = ""; resetResult(); draft.focus(); };
  $("#writing-copy").onclick = attempt(() => copyText(result.value));
  draft.oninput = resetResult;
  result.oninput = controls;
  draft.onkeydown = (e) => {
    if (e.ctrlKey && e.key === "Enter" && !e.isComposing) { e.preventDefault(); run.click(); }
  };
  run.onclick = async () => {
    const original = draft.value;
    busy = true;
    message.textContent = "";
    controls();
    try {
      await saving;
      if (draft.value !== original) return;
      const response = await api("rewrite", { text: original });
      if (draft.value !== original) return;
      result.value = response.text;
      $("#writing-result").hidden = false;
      $("#writing-result").scrollIntoView({ block: "nearest" });
    } catch (e) {
      if (draft.value === original) message.textContent = e.message;
    } finally {
      busy = false;
      controls();
    }
  };
}
