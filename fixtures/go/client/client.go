package client
import l "example.org/check/lib"
func Run(s l.Sender, q l.Queue, f func()) {
//line alias.go:42
  _ = "中😀"; q.Send()
  s.Send()
  f()
  go q.Send()
  defer q.Send()
  _ = l.Identity[int](1)
  _ = int(2)
  _ = Platform()
}
