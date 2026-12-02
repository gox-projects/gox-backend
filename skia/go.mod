module github.com/gox-projects/gox-backend/skia

go 1.27.2

replace github.com/robertpanvip/gox-core => ../../gox-core

require (
	github.com/ahati/yoga-go-binding v0.1.0
	github.com/robertpanvip/gox-core v0.0.0-00010101000000-000000000000
	github.com/gox-projects/gox-backend/third_party/skia v0.0.0
)

require (
	github.com/go-text/typesetting v0.3.5 // indirect
	github.com/richardwilkes/canvas v0.3.2 // indirect
	golang.org/x/image v0.45.0 // indirect
)

replace github.com/gox-projects/gox-backend/third_party/skia => ../third_party/skia
