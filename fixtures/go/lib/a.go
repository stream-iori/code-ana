package lib
type Sender interface { Send() }
type SMS struct{}
type Mail struct{}
func (*SMS) Send() {}
func (Mail) Send() {}
type Queue struct { *SMS }
func Identity[T any](v T) T { return v }
