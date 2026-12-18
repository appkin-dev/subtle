"use strict";

// Deliver claimed dictation directly to Draft even if focus has moved since recording started.
function insertDraft(text) {
  const draft = $("#dictation-try");
  const before = draft.value.slice(0, draft.selectionStart), after = draft.value.slice(draft.selectionEnd);
  const insert = (/\S$/.test(before) ? " " : "") + text + (/^\S/.test(after) ? " " : "");
  draft.setRangeText(insert, draft.selectionStart, draft.selectionEnd, "end");
  draft.dispatchEvent(new Event("input", { bubbles: true }));
}

/* Only shared output preferences go through settings. */
{
  const draft = $("#dictation-try"), result = $("#rewritten"), run = $("#rewrite");
  const target = $("#dictation-target"), style = $("#dictation-style"), instructions = $("#writing-instructions");
  const message = $("#writing-message");
  let busy = false, saving = Promise.resolve();

  function controls() {
    const literal = style.value === "exact", unchanged = literal && !target.value;
    const tooLong = !unchanged && Array.from(draft.value).length > 4000;
    run.hidden = unchanged;
    run.disabled = busy || unchanged || tooLong || !draft.value.trim() || S.settings.llm_provider === "none";
    run.textContent = busy ? "Working…" : literal ? "Translate" : "Rewrite";
    $("#writing-copy").disabled = !result.value.trim();
    $("#draft-copy").disabled = !draft.value.trim();
    $("#writing-clear").disabled = busy || !(draft.value || result.value);
    for (const field of [target, style, instructions, result]) field.disabled = busy;
    for (const b of document.querySelectorAll("[data-insert]")) b.disabled = busy;
    const s = S.settings;
    $("#writing-info").textContent = unchanged
      ? "Word for word keeps the original text. Copy your draft directly."
      : s.llm_provider === "none" ? "Choose a language model in Settings to rewrite a draft."
      : `${s.llm_provider === "local" ? "Runs on this computer" : "Sends text and instructions to " + S.status.llm_api}. Ctrl + Enter to ${literal ? "translate" : "rewrite"}.`;
    $("#writing-options summary").textContent = instructions.value.trim() ? "Custom instructions · On" : "Custom instructions";
    if (tooLong) message.textContent = "Work with up to 4,000 characters at a time.";
  }

  RENDER.writing = () => {
    const s = S.settings;
    if (!target.options.length) {
      options(target, [["", "Original language"], ...byName(S.languages.target)], s.dictation_target);
      options(style, [["polish", "Polished"], ["concise", "Concise"], ["professional", "Professional"],
        ["friendly", "Friendly"], ["exact", "Word for word"]], s.dictation_style);
      instructions.value = s.writing_instructions;
    }
    controls();
  };
  if (S.settings.dictation_style) mark("writing");  // the state may arrive before this script

  function resetResult() {
    message.textContent = "";
    result.value = "";
    $("#writing-result").hidden = true;
    controls();
  }

  function preferences() {
    const changes = { dictation_target: nullable(target.value), dictation_style: style.value, writing_instructions: instructions.value };
    saving = saving.catch(() => {}).then(() => api("settings", { changes }));
    saving.catch((err) => { message.textContent = err.message; });
    controls();
  }
  for (const field of [target, style, instructions]) field.addEventListener("change", preferences);

  $("#dictation-list").addEventListener("click", (e) => {
    const button = e.target.closest("[data-insert]");
    if (!button || busy) return;
    const item = S.dictation[button.dataset.insert];
    const text = item?.text || item?.heard || item?.typed;
    if (!text) return;
    insertDraft(text);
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
