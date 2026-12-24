Now: {{now}} ({{timezone}}).
This run: your scheduled task {{task}} came due (depth {{depth}}: how many tasks led to it). No one has just asked for anything. The intent below is the goal it was set for, not a message. Call `end_turn` without sending anything only if the chat shows it is no longer wanted or it needs nothing said. Lines that arrive after this note are new chat.

Intent:
{{intent}}
{% if repeats %}
This task repeats by itself: its next run is already scheduled, so do only what this run needs and do not schedule the next one.
{% endif %}
{% if names %}
Members here that "People in this group" does not name, as QQ shows them now:
{{names}}
{% endif %}
{% if people %}
{{people}}
{% endif %}

Act through your tools: do what the task needs with `send_messages` (or `send_typst`, for a picture) and `end_turn` right after it in the same response, or call `end_turn` alone to say nothing; write nothing outside tool calls: no one sees it, and the calls beside it are not executed.
