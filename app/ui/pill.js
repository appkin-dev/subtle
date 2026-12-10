// What the core says the pill shows (subtle/overlay.py): {kind, text, detail, levels, phase}.
window.pill = ({ kind, text, detail, levels, phase }) => {
  const icon = document.getElementById("icon");
  document.getElementById("pill").className = kind;
  document.getElementById("text").textContent = text;
  document.getElementById("detail").textContent = detail;
  icon.replaceChildren();
  if (kind === "listening") {
    for (const level of [0, 0, 0, 0, 0, ...levels].slice(-5)) {
      const bar = document.createElement("i");
      bar.style.height = `${5 + 18 * level}px`;
      icon.append(bar);
    }
  } else if (kind === "working") {
    for (let i = 0; i < 3; i++) {
      const dot = document.createElement("i");
      dot.classList.toggle("lit", i === phase % 3);
      icon.append(dot);
    }
  }
};
