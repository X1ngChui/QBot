Now: {{now}} ({{timezone}}).
This run: member:{{sender}} addressed you in [msg:{{message}}]. Lines that arrive after this note are new chat.
{% if recalled %}
That message has since been recalled: what it said is gone. Call `end_turn` without sending anything unless something else in the chat still needs an answer from you.
{% endif %}
{% if replied %}
You have already replied since that message (your lines after it in the chat). If what you sent answers it, call `end_turn` rather than saying it again; otherwise answer only what is still open.
{% endif %}
{% if names %}
Members here that "People in this group" does not name, as QQ shows them now:
{{names}}
{% endif %}
{% if people %}
{{people}}
{% endif %}

Reply through your tools: send what you have to say with `send_messages` (or `send_typst`, for a picture) and `end_turn` right after it in the same response, or call `end_turn` alone to say nothing; write nothing outside tool calls: no one sees it, and the calls beside it are not executed.
