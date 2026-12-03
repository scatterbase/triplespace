"""Generate a MediaWiki XML dump of N items for the inverse-projection measurement.
P1 string; P2 "part of" (item); P3 "has part" (item); P4 "inverse property" (property);
P5 "related" (item, no rule). P2 declares P3 its inverse. Each item has a string statement
and one item-valued statement: with P2 in mode `ruled`, P5 in mode `unruled`, to one of
N/10 wholes."""
import json, sys
from xml.sax.saxutils import escape
n = int(sys.argv[1]); mode = sys.argv[2]; out = sys.argv[3]
def snak(p, dt, val, vt): return {"snaktype":"value","property":p,"datatype":dt,"datavalue":{"value":val,"type":vt}}
def page(title, ns, pid, rev, model, body):
    return (f'<page><title>{title}</title><ns>{ns}</ns><id>{pid}</id><revision><id>{rev}</id>'
            f'<timestamp>2026-01-01T00:00:00Z</timestamp><contributor><username>Alice</username><id>7</id></contributor>'
            f'<model>{model}</model><format>application/json</format>'
            f'<text xml:space="preserve">{escape(json.dumps(body))}</text></revision></page>\n')
with open(out, "w") as f:
    f.write('<mediawiki xmlns="http://www.mediawiki.org/xml/export-0.11/" version="0.11" xml:lang="en">\n'
            '<siteinfo><sitename>Bench</sitename><namespaces>'
            '<namespace key="120" case="first-letter">Item</namespace>'
            '<namespace key="122" case="first-letter">Property</namespace></namespaces></siteinfo>\n')
    props = [("P1","string","note"),("P2","wikibase-item","part of"),("P3","wikibase-item","has part"),
             ("P4","wikibase-property","inverse property"),("P5","wikibase-item","related")]
    rev = 1
    for i,(pid,dt,label) in enumerate(props):
        claims = {}
        if pid == "P2":
            claims = {"P4":[{"mainsnak":snak("P4","wikibase-property",{"entity-type":"property","numeric-id":3,"id":"P3"},"wikibase-entityid"),
                              "type":"statement","rank":"normal","id":"P2$00000000-0000-4000-8000-000000000001"}]}
        f.write(page(f"Property:{pid}",122,i+1,rev,"wikibase-property",
                     {"type":"property","id":pid,"datatype":dt,"labels":{"en":{"language":"en","value":label}},"claims":claims})); rev+=1
    p = "P2" if mode == "ruled" else "P5"
    wholes = max(1, n//10)
    for i in range(1, n+1):
        q = f"Q{i}"; target = f"Q{(i % wholes) + 1}"
        if target == q: target = f"Q{wholes+1}" if wholes+1 <= n else "Q1"
        claims = {"P1":[{"mainsnak":snak("P1","string",f"item {i}","string"),"type":"statement","rank":"normal",
                         "id":f"{q}$00000000-0000-4000-8000-{i:012d}"}],
                  p:[{"mainsnak":snak(p,"wikibase-item",{"entity-type":"item","numeric-id":int(target[1:]),"id":target},"wikibase-entityid"),
                      "type":"statement","rank":"normal","id":f"{q}$00000000-0000-4000-9000-{i:012d}"}]}
        f.write(page(f"Item:{q}",120,100+i,rev,"wikibase-item",
                     {"type":"item","id":q,"labels":{"en":{"language":"en","value":f"Item {i}"}},"claims":claims})); rev+=1
    f.write("</mediawiki>\n")
