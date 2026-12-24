cbuffer UserData : register(b0) { uint4 reservedData; uint4 rootData; }
ByteAddressBuffer bufferTable : register(t252, space1);
ByteAddressBuffer viewTable : register(t253, space1);

// The byte address indexes one 32-byte descriptor per table word.
uint tableOffset(uint baseAddress, uint offset)
{
    return ((baseAddress + offset) >> 5u) << 2u;
}
