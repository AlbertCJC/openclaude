---
name: review
description: Review uncommitted changes for bugs, security issues and simplifications.
argument-hint: "[focus]"
allowed-tools: Bash(git diff) Bash(git status)
---
Review the uncommitted changes (run `git diff` and `git diff --staged`). Report bugs, security issues and simplifications, most severe first, with path:line.
