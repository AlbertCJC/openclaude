---
name: using-skills
description: How to find and use skills. Always loaded.
always: true
user-invocable: false
---
Skills are packaged instructions for specific kinds of work, listed under "# Skills" below.
- Before acting on a request, check that list. If a skill fits the task, call the `skill` tool with its name (and any arguments) first, then follow what it says.
- Plugin skills are named `plugin:skill`; use the full name.
- If a skill turns out not to fit, say so and continue normally. Don't load skills for small talk or one-line answers.
