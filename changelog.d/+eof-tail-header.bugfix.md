`IncompleteFrame` at EOF is again limited to a short legacy tail after
a frame with no `sections` key. A short frame after `sections: []`,
and a first frame whose line 3 is not a number, report
`InvalidNumberFormat`.
