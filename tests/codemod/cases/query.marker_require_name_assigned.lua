function handle()
  record = { title = "hi" }
  local a = Record.load(params.uri)
  return { record = record, a = a }
end
