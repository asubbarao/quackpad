# Required quackapi queue fix

`queue-volatility.patch` applies to quackapi `ac8701a64c85ecdd73dbdaa7f6a589658223dc53`.
It marks every enqueue, ack, nack and renew scalar overload `VOLATILE`.

A native Quackpad debug build crashed in `ExpressionExecutor::EvaluateScalar`
while preparing `SELECT quackapi_enqueue('quackpad_session', ?)` because the
mutation was treated as a constant expression but returns a flat vector.
Independent of the assertion, evaluating queue mutations during optimization
is incorrect. The patch fixes their extension declarations; the application
also refuses to start its listener if any queue mutation lacks side effects.

The matching test artifact is built from DuckDB v1.5.5 and this patch. It is
separate from the unpatched 1.5.4 benchmark artifact. Apply the patch to the
quackapi source and rebuild its loadable extension for the app's DuckDB ABI.
The patch has not yet been merged upstream.
