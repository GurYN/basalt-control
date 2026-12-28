# Checks the tool calls of an answer against a BFCL problem (case.json, answer.json beside this file); prints "passed total".
# The rules follow the Python path of the Berkeley Function Calling Leaderboard's ast_checker.py
# (github.com/ShishirPatil/gorilla, Apache-2.0), rewritten here without its package imports.
import json, os, re, sys

D = os.path.dirname(os.path.abspath(__file__))
TYPES = {"string": str, "integer": int, "float": float, "boolean": bool, "array": list, "tuple": list, "dict": dict, "any": str}
NESTED = ("array", "tuple")


def std(s):
    return re.sub(r"[ \,\.\/\-\_\*\^]", "", s).lower().replace("'", '"')


def answer_type(possible):
    for a in possible:
        if a != "":
            return type(a)
    return None


def type_check(param, value, possible, expected, nested):
    """(valid, is_variable, error)"""
    wanted = answer_type(possible)
    is_variable = wanted is not None and wanted != expected
    if type(value) == expected:
        if nested is None:
            return True, is_variable, ""
        for item in possible:
            flag = True
            if type(item) == list:
                for v in value:
                    if not type_check(param, v, item, nested, None)[0]:
                        flag = False
                        break
            if flag:
                return True, is_variable, ""
        return False, False, "nested type of %r" % param
    if wanted is not None and type(value) == wanted:
        return True, True, ""
    return False, False, "type of %r: %s" % (param, type(value).__name__)


def std_list(xs):
    return [std(x) if type(x) == str else x for x in xs]


def dict_check(value, possibles):
    err = "dict unclear"
    for possible in possibles:
        if possible == "":
            continue
        ok = True
        for k, v in value.items():
            if k not in possible:
                ok, err = False, "unexpected dict key %r" % k
                break
            sv = std(v) if type(v) == str else v
            if sv not in std_list(possible[k]):
                ok, err = False, "dict value of %r: %r" % (k, v)
                break
        if ok:
            for k, v in possible.items():
                if k not in value and "" not in v:
                    ok, err = False, "missing dict key %r" % k
                    break
        if ok:
            return ""
    return err


def list_dict_check(value, possibles):
    err = "list of dict unclear"
    for possible in possibles:
        if len(value) != len(possible):
            err = "wrong number of dictionaries"
            continue
        ok = True
        for i in range(len(value)):
            err = dict_check(value[i], [possible[i]])
            if err:
                ok = False
                break
        if ok:
            return ""
    return err


def simple(desc, item, truth):
    possible = list(truth.values())[0]
    name = desc["name"].replace(".", "_")
    props = desc["parameters"]["properties"]
    if name not in item:
        return "function %r not called" % name
    args = item[name]
    for p in desc["parameters"]["required"]:
        if p not in args:
            return "missing required parameter %r" % p
    for p, value in args.items():
        if p not in props or p not in possible:
            return "unexpected parameter %r" % p
        kind = props[p]["type"]
        expected = TYPES[kind]
        nested = TYPES[props[p]["items"]["type"]] if kind in NESTED else None
        if kind == "float" and type(value) == int:
            value = float(value)
        ok, is_variable, err = type_check(p, value, possible[p], expected, nested)
        if not ok:
            return err
        if not is_variable:
            if expected == dict:
                err = dict_check(value, possible[p])
                if err:
                    return err
                continue
            if expected == list and nested == dict:
                err = list_dict_check(value, possible[p])
                if err:
                    return err
                continue
            if expected == str:
                if std(value) not in [std(x) for x in possible[p] if type(x) == str]:
                    return "value of %r: %r, expected one of %r" % (p, value, possible[p])
                continue
            if expected == list:
                if std_list(value) not in [std_list(x) for x in possible[p]]:
                    return "value of %r: %r, expected one of %r" % (p, value, possible[p])
                continue
        if value not in possible[p]:
            return "value of %r: %r, expected one of %r" % (p, value, possible[p])
    for p in possible:
        if p not in args and "" not in possible[p]:
            return "parameter %r not given" % p
    return ""


def find(descs, name):
    for d in descs:
        if d["name"] == name:
            return d
    return None


def check(case, out):
    cat, descs, truth = case["category"], case["functions"], case["truth"]
    if "irrelevance" in cat:
        return "" if not out else "called a function when none fits"
    if "parallel" in cat:
        if len(out) != len(truth):
            return "wrong number of calls: %d for %d" % (len(out), len(truth))
        matched = []
        for t in truth:
            desc = find(descs, list(t.keys())[0])
            err = "no call"
            for i in range(len(out)):
                if i in matched:
                    continue
                err = simple(desc, out[i], t)
                if not err:
                    matched.append(i)
                    break
            if err:
                return err
        return ""
    if len(out) != len(truth):
        return "wrong number of calls: %d for %d" % (len(out), len(truth))
    return simple(find(descs, list(truth[0].keys())[0]), out[0], truth[0])


try:
    case = json.load(open(os.path.join(D, "case.json"), encoding="utf-8"))
    out = json.load(open(os.path.join(D, "answer.json"), encoding="utf-8"))
    err = check(case, out)
except Exception as e:
    err = type(e).__name__ + ": " + str(e)
if err:
    sys.stderr.write(err[:220] + "\n")
print(0 if err else 1, 1)
