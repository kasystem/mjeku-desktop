-- Mjeku 0.6.6 (2026-11-29): login card (RFID / barcode) per doctor, synced across the clinic's devices.
-- Additive and nullable: older Mjeku versions never send the column and keep working.
-- Until this runs, 0.6.6 resends doctor_accounts without card_hash (cards then stay on the device).
-- Apply to the PROGRAMERI POS project (schema mjeku) and, if still used, to the legacy Mjeku project (schema public).
alter table mjeku.doctor_accounts add column if not exists card_hash text;
notify pgrst, 'reload schema';
