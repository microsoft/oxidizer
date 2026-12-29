# Observed interest query

`Sink::is_interested` asks processors directly using the supplied event description.
It returns when any processor accepts, including across composite leaves, without entering delivery.

The query does not share decisions with emission. Emission asks the processors again and builds its own recipient bitmask, following the [design](../DESIGN.md).
Keeping the query independent lets external sources check interest before collecting fields without reserving recipients.
