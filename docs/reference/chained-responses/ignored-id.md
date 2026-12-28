# A provider that ignores the id

A gateway can answer `200` and ignore `previous_response_id`: the model sees only the new
input. It does not echo the id; OpenAI's API is expected to (response object and `response.created` carry it; *unverified*).
adam-gateway uses the id and does not echo it (*verified* 2026-12-28, 6.18.3 and 6.19.0); from 6.19.0 its header `Another-Tools: previous` is proof as good as the echo.
So the client checks every chained call for one of the two. `complete`: the response must carry the id sent. `stream`: the first event must be a
`response.created` carrying it (the client reads to it. Then decodes the whole stream, those bytes included, so no delta is
lost). On a missing or different echo the client drops that answer, logs one warning. And resends with the whole history,
`store: false` and no id, as does every later call of that client and its clones. A provider that echoes keeps its chain.
A later answer with the header turns chaining on again: the gateway was replaced by one that keeps responses.
