The metadata schema types `bonds` order as an integer with
endpoints -9223372036854775808 and 9223372036854775807.
CON line 2, clause 24, says that the schema is informative and the
clauses decide.
Those endpoints are not an exact match for the strict check.
Some integers just below the minimum still validate.
A fractional order such as `1.5` no longer validates.
