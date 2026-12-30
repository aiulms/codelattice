package main

import (
	"fmt"

	"example.com/portable-smoke/internal/service"
)

func main() {
	svc := &service.OrderService{}
	defer svc.Close()
	go svc.Create("order-1")
	fmt.Println("started")
}
