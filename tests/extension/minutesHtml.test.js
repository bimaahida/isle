// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 zickrian

import assert from 'node:assert/strict';
import {test} from 'node:test';

import {minutesToHtml, minutesToText} from '../../gnome-extension/src/minutesHtml.js';

const MINUTES = `**Leave App System Demo**
**22 December 2026 | 53 minutes**
Participants: Martin, Bima, Annie and you.

**TL;DR**
The flow worked, but **data privacy** is unresolved.

**What has been built**
- Leave application through Slack.
- PDFs <emailed> & logged.

**Action items**
| Owner | Action |
|---|---|
| Bima | Remove contract date fields. |
| Annie | Validate the _carry-forward_ formula. |`;

test('minutes become HTML with titles, points and tables', () => {
    const html = minutesToHtml(MINUTES);
    assert.ok(html.startsWith('<meta charset="utf-8">'));
    assert.ok(html.includes('<p><b>Leave App System Demo</b><br><b>22 December 2026 | 53 minutes</b><br>Participants: Martin, Bima, Annie and you.</p>'));
    assert.ok(html.includes('but <b>data privacy</b> is unresolved.'));
    assert.ok(html.includes('<ul><li>Leave application through Slack.</li><li>PDFs &lt;emailed&gt; &amp; logged.</li></ul>'));
    assert.ok(html.includes('<table><tr><th>Owner</th><th>Action</th></tr><tr><td>Bima</td><td>Remove contract date fields.</td></tr>'));
    assert.ok(html.includes('<td>Validate the <i>carry-forward</i> formula.</td>'));
    assert.ok(!html.includes('---'));
    assert.equal(minutesToHtml(''), '<meta charset="utf-8">');
});

test('minutes become plain text for a notification', () => {
    const text = minutesToText(MINUTES);
    assert.ok(text.startsWith('Leave App System Demo\n22 December 2026 | 53 minutes'));
    assert.ok(text.includes('• Leave application through Slack.'));
    assert.ok(text.includes('• Bima: Remove contract date fields.'));
    assert.ok(!text.includes('**') && !text.includes('|---'));
});
