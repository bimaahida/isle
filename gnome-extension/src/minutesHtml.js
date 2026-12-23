// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

/** The meeting minutes the AI writes (a small Markdown: **bold** titles, `- ` points, `|` tables) as HTML, so they
 * paste into Slack, a chat or a document with their bold, points and tables; and as plain text, for a notification.
 * GNOME-free, so it is tested anywhere. */

/** `text` with HTML's special characters escaped. */
function escaped(text) {
    return text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;');
}

/** One line's inline marks: **bold**, *italic* or _italic_, `code`. */
function inline(text) {
    return escaped(text)
        .replace(/\*\*(.+?)\*\*/g, '<b>$1</b>')
        .replace(/(^|[\s(])\*(?!\s)(.+?)\*(?=$|[\s.,;:!?)])/g, '$1<i>$2</i>')
        .replace(/(^|[\s(])_(?!\s)(.+?)_(?=$|[\s.,;:!?)])/g, '$1<i>$2</i>')
        .replace(/`(.+?)`/g, '<code>$1</code>');
}

/** A table row's cells. */
function cells(line) {
    return line.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map(cell => cell.trim());
}

/** The minutes as HTML: paragraphs, points, tables. */
export function minutesToHtml(markdown) {
    const out = [];
    const lines = (markdown ?? '').replace(/\r/g, '').split('\n');
    for (let i = 0; i < lines.length;) {
        const line = lines[i].trim();
        if (!line) {
            i++;
        } else if (line.startsWith('|')) {
            const rows = [];
            for (; i < lines.length && lines[i].trim().startsWith('|'); i++) {
                // The line under the header (|---|---|) only marks it.
                if (!/^\|?[\s:|-]+\|?$/.test(lines[i].trim()))
                    rows.push(cells(lines[i]));
            }
            const [head, ...body] = rows;
            out.push(`<table><tr>${head.map(cell => `<th>${inline(cell)}</th>`).join('')}</tr>${
                body.map(row => `<tr>${row.map(cell => `<td>${inline(cell)}</td>`).join('')}</tr>`).join('')}</table>`);
        } else if (/^[-*•]\s/.test(line)) {
            const items = [];
            for (; i < lines.length && /^\s*[-*•]\s/.test(lines[i]); i++)
                items.push(`<li>${inline(lines[i].trim().replace(/^[-*•]\s+/, ''))}</li>`);
            out.push(`<ul>${items.join('')}</ul>`);
        } else {
            const paragraph = [];
            for (; i < lines.length && lines[i].trim() && !/^(\||[-*•]\s)/.test(lines[i].trim()); i++)
                paragraph.push(inline(lines[i].trim()));
            out.push(`<p>${paragraph.join('<br>')}</p>`);
        }
    }
    return `<meta charset="utf-8">${out.join('')}`;
}

/** The minutes as plain text: no marks, tables as "a: b" points. */
export function minutesToText(markdown) {
    return (markdown ?? '').replace(/\r/g, '').split('\n')
        .filter(line => !/^\s*\|[\s:|-]+\|\s*$/.test(line))
        .map(line => line.trim().startsWith('|') ? `• ${cells(line).join(': ')}` : line)
        .map(line => line.replace(/\*\*(.+?)\*\*/g, '$1').replace(/^(\s*)[-*]\s/, '$1• ').replace(/`(.+?)`/g, '$1'))
        .join('\n')
        .replace(/\n{3,}/g, '\n\n')
        .trim();
}
