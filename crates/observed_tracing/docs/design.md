# Tracing bridge

The bridge routes tracing events through an observed sink so they share its
enrichment, processing and destination routing. Events retain their names,
severity, source location and field values. Tracing spans are not exported and
do not supply observed enrichment.

## Complete subscriber by default

The bridge accepts an event only when both its custom metadata predicate and
the sink's current interest accept it. When observed is the only tracing
consumer, the complete subscriber applies this decision before caller field
expressions run. Rejection avoids caller computation and the bridge's field
recording, formatting and dispatch.

The subscriber is constructed without installing it. Applications choose
whether to use scoped or global dispatch. Its opaque return type does not expose
span lookup for composition. Any compatible later-added layers are subject to
its observed-based global admission, so they are not independent consumers.

## Advanced layered composition

Independent consumers require layer-local filtering on a registry-compatible
subscriber. Other layers can then receive events rejected by this bridge.
This independence trades away caller-side work avoidance: expressions can
execute even when every layer rejects an event. The bridge still avoids its
own recording, formatting and dispatch.

Span creation and context remain independent of log interest in either mode.

## Interest can change

Processor initialization and custom predicates can change interest between
emissions. For example, a delayed processor accepts events while buffering,
then delegates interest to its initialized destinations. The bridge observes
these changes without rebuilding the subscriber or requiring cache invalidation.
It does not derive a fixed tracing maximum level from current destination state.
Both modes therefore retain a metadata-check cost per emission rather than
providing a cached static-level fast path. Native observed emission is unaffected.
Accepted events pay this admission cost in addition to normal downstream routing.

Early acceptance is not a delivery guarantee. Observed retains its ordinary
downstream routing checks, and destinations can reject an event after the
initial metadata query.

See the [implementation guide](implementation.md) for the filtering and
metadata-sharing structure.
