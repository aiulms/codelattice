package service

type BaseService struct{}

func (b *BaseService) Audit(event string) {}

type Repository interface {
	Save(id string) error
}

type MemoryRepo struct{}

func (r *MemoryRepo) Save(id string) error {
	return nil
}

type OrderService struct {
	BaseService
	repo Repository
}

func (s *OrderService) Create(id string) error {
	s.Audit("create")
	_ = formatOrderID(id)
	return s.repo.Save(id)
}

func (s *OrderService) Close() {}
