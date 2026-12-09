function handle(input, ctx)
  record = { title = "hi" }
  -- codemod: 'record' is bound by this script, so this use cannot be rewritten -- rename the binding, then rewrite this use by hand
  local a = Record.load(input.uri)
  return { record = record, a = a }
end
