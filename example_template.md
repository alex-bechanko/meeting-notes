# {{title}}
**Date:** {{date}}{{#if start_time}} {{start_time}}–{{end_time}}{{/if}}
{{#if location}}**Location:** {{location}}{{/if}}
{{#if description}}## Description
{{description}}{{/if}}
{{#if attendees}}## Attendees
{{#each attendees}}- {{#if name}}{{name}} {{/if}}{{#if email}}<{{email}}>{{/if}}
{{/each}}{{/if}}
{{#if link}}[Open in Google Calendar]({{link}}){{/if}}
