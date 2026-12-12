package client
import "fmt"
func Name() string { return fmt.Sprint("Linux or Darwin", Platform()) }
