// @ts-check
// Copies text that is still being fetched. WebKit lets a page write the
// clipboard only while handling a click; a ClipboardItem made from a
// promise is written in the click, and its text filled in when it arrives.

/** @param {Promise<string>} text */
// eslint-disable-next-line no-unused-vars
async function copyText(text) {
  try {
    const blob = text.then((t) => new Blob([t], { type: "text/plain" }));
    await navigator.clipboard.write([new ClipboardItem({ "text/plain": blob })]);
    return;
  } catch {
    // Older WebKit: fall through, rethrowing if the text itself failed.
  }
  const t = await text;
  try {
    await navigator.clipboard.writeText(t);
  } catch {
    const area = document.createElement("textarea");
    area.value = t;
    document.body.append(area);
    area.select();
    document.execCommand("copy");
    area.remove();
  }
}
