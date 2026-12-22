# Required quackapi queue fix

`queue-volatility.patch` applies to quackapi `ac8701a64c85ecdd73dbdaa7f6a589658223dc53`.
It marks every enqueue, ack, nack and renew scalar overload `VOLATILE`.

A native Quackpad debug build crashed in `ExpressionExecutor::EvaluateScalar`
while preparing `SELECT quackapi_enqueue('quackpad_session', ?)` because the
mutation was treated as a constant expression but returns a flat vector.
Independent of the assertion, evaluating queue mutations during optimization
is incorrect. The patch fixes their extension declarations; the application
also refuses to start its listener if any queue mutation lacks side effects.

Apply the patch to the quackapi source at that revision and build its
loadable extension for the DuckDB version the app uses (2.0.0). Then set
`quackapi_path` in Quackpad's `settings.json` to the built
`quackapi.duckdb_extension`. The patch was written against a DuckDB 1.5.5
build and had not been merged upstream when Quackpad's development stopped;
check upstream first, since a newer quackapi may no longer need it.
