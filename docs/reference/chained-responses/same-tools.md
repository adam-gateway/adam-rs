# The same tools

A tool list is often the largest part of a chained request. adam-gateway takes `"tools": "previous"` beside
`previous_response_id`: the tools of that response, again (from 6.19.0, *verified* 2026-12-28 with its image).

The client sends it when all hold:

- the last answer of this endpoint had the header `Another-Tools: previous`;
- the request chains, and the turn it chains to has a tools fingerprint (`ResponseLink::tools`);
- the request's tools have that fingerprint. A changed list is sent whole, once.

An older gateway takes the word without an error and gives the model no tools. So an answer to such a call without the header is
dropped, and the call goes again with the whole history and the whole list. That happens when a gateway is rolled back between
two calls. A `404` with `previous_tools_not_found` does the same.

`ResponseLink::tools` is optional: a journal written before it reads as no fingerprint, and its next call sends the list.
