// Multisampled entry points: the shared body reads depth with textureLoad, so the
// only difference from the single-sampled build is the binding type.
@fragment fn fs_composite_ms(input:ScreenOutput)->Resolved{return composite_resolve(input);}
