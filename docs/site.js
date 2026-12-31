// Copy buttons. Without JavaScript they are hidden and the command stays selectable.
document.documentElement.classList.add("js");
document.addEventListener("DOMContentLoaded", function () {
  var text = document.documentElement.lang === "fa"
    ? { copied: "کپی شد", copiedLong: "دستور کپی شد.", manual: "\u2318C را بزنید", manualLong: "دستور انتخاب شد. برای کپی، کلیدهای Command و C را بزنید." }
    : { copied: "Copied", copiedLong: "Command copied.", manual: "Press \u2318C", manualLong: "Command selected. Press Command C to copy." };
  document.querySelectorAll(".copy").forEach(function (b) {
    var timer, label = b.textContent, status = document.getElementById("copy-status");
    b.addEventListener("click", function () {
      var el = document.getElementById(b.dataset.copy);
      function done(short, spoken) {
        clearTimeout(timer);
        b.textContent = short;
        status.textContent = spoken;
        timer = setTimeout(function () { b.textContent = label; status.textContent = ""; }, 1800);
      }
      // Without clipboard access, select the command so it can be copied by hand.
      function manual() {
        getSelection().selectAllChildren(el);
        done(text.manual, text.manualLong);
      }
      if (!navigator.clipboard) return manual();
      navigator.clipboard.writeText(el.textContent.trim()).then(function () { done(text.copied, text.copiedLong); }, manual);
    });
  });
});
