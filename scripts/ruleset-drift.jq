# ruleset-drift.jq — compare one live ruleset with its ruleset file (SMA-1026).
# apply-repo-config.sh runs it:
#
#   jq -n -r --arg name NAME --slurpfile live LIVE.json --slurpfile file FILE.json \
#       -f scripts/ruleset-drift.jq
#
# Output: one line for each difference, "CLASS<TAB>NAME: CLASS PATH: text".
# UNDECLARED: the live ruleset has an item that the file does not have.
# CHANGED: all other differences.

# The live side has these fields only because the server adds them. Add a name
# here only if GitHub documents the top-level field as read-only.
def server_fields:
  ["id", "node_id", "source", "source_type", "created_at", "updated_at",
   "_links", "current_user_can_bypass"];

def checks_path: "rules.required_status_checks.parameters.required_status_checks";

def line($class; $path; $text): "\($class)\t\($name): \($class) \($path): \($text)";

def removed: "live only, the PUT removes it";
def added: "file only, the PUT adds it";

# The key of an array entry, for the three arrays that have one.
def entry_key($path):
  if $path == "rules" then .type
  elif $path == checks_path then .context
  else "\(.actor_type):\(.actor_id)"
  end
  | tostring;

def entry_path($path; $key):
  if $path == "rules" then "rules.\($key)" else "\($path)[\($key | tojson)]" end;

# An object from the entries. A duplicate key is an error, because one entry
# would otherwise disappear.
def by_key($path; $side):
  reduce .[] as $entry ({};
    ($entry | entry_key($path)) as $key
    | if has($key)
      then error("\($name): duplicate key \($key | tojson) in \($path) of the \($side) side")
      else .[$key] = $entry
      end);

# The entries of the input that have no equal entry in $other. Each entry of
# $other removes one entry only.
def minus($other):
  reduce $other[] as $item (.;
    (map(. == $item) | index(true)) as $i
    | if $i == null then . else del(.[$i]) end);

def diff($path; $live; $file):
  if ($path == "rules" or $path == "bypass_actors" or $path == checks_path)
      and ($live | type) == "array" and ($file | type) == "array"
  then
    ($live | by_key($path; "live")) as $l
    | ($file | by_key($path; "file")) as $f
    | (($l | keys_unsorted[]) as $k
       | entry_path($path; $k) as $p
       | if $f | has($k) then diff($p; $l[$k]; $f[$k])
         elif $path == "rules" then line("UNDECLARED"; $p; "live \($l[$k] | tojson), file has no value")
         else line("CHANGED"; $p; removed)
         end),
      (($f | keys_unsorted[]) as $k
       | select($l | has($k) | not)
       | line("CHANGED"; entry_path($path; $k); added))
  elif ($live | type) == "object" and ($file | type) == "object"
  then
    (($live | keys_unsorted[]) as $k
     | (if $path == "" then $k else "\($path).\($k)" end) as $p
     | if $file | has($k) then diff($p; $live[$k]; $file[$k])
       else line("UNDECLARED"; $p; "live \($live[$k] | tojson), file has no value")
       end),
    (($file | keys_unsorted[]) as $k
     | select($live | has($k) | not)
     | line("CHANGED"; if $path == "" then $k else "\($path).\($k)" end; added))
  elif ($live | type) == "array" and ($file | type) == "array"
  then
    (($live | minus($file))[] | line("CHANGED"; $path; "\(removed): \(tojson)")),
    (($file | minus($live))[] | line("CHANGED"; $path; "\(added): \(tojson)"))
  elif $live != $file
  then line("CHANGED"; $path; "live \($live | tojson), file \($file | tojson)")
  else empty
  end;

if ($live | length) != 1 or ($live[0] | type) != "object"
then error("\($name): the live ruleset is not one JSON object")
elif ($file | length) != 1 or ($file[0] | type) != "object"
then error("\($name): the ruleset file is not one JSON object")
# GitHub hides this field from a token without write access to the ruleset.
elif ($live[0].bypass_actors | type) != "array"
then error("\($name): the live ruleset has no bypass_actors; use a token with write access to the rulesets")
else diff(""; $live[0] | delpaths([server_fields[] | [.]]); $file[0])
end
