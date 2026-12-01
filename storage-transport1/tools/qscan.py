"""List every D2 race in each boot log with its terminal (queued_message_delivered = decided by
rule Q) and the queue-identity line counts. Usage: qscan.py CHECKER LOG..."""
import importlib.util, sys
spec = importlib.util.spec_from_file_location("d2", sys.argv[1]); d2 = importlib.util.module_from_spec(spec); spec.loader.exec_module(d2)
for path in sys.argv[2:]:
    text = open(path, errors="replace").read()
    rep = d2.check_text(text)
    c = lambda k: text.count(k)
    races = [(e.get("line"), e.get("route"), e.get("terminal"), e.get("queued")) for e in rep.events]
    print(f"{path}\n  {d2.summary(rep)}\n  enq={c('IPC_EP_ENQ ')} deliv={c('IPC_RECV_QUEUED_DELIVERED ')} "
          f"roll={c('IPC_RECV_QUEUED_TAKE_ROLLED_BACK ')} races={races}")
