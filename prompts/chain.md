Decide whether the new request continues the same task as the previous turn. The input has "Previous final reply:" (the assistant's last message of the previous turn) and "New request:". Answer only with the JSON required by the schema.

Use `continuation: true` when the new request resumes, retries, checks progress on, corrects or refines the previous work; when it answers a question asked in the previous reply; or when it is a short instruction that only makes sense after that reply.

Use `continuation: false` when the request starts another task or subject, even within the same project.

Explain the decision briefly in the `reason` field, written in Brazilian Portuguese.
