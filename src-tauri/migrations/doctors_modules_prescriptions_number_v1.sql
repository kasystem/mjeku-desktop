-- Mjeku 0.6.28 (2026-12-03): columns the app already sends but the cloud (schema mjeku) does not have.
-- Additive and nullable: no existing row changes, older Mjeku versions keep working.
-- Project: qomktqjbghdzwomlbhvb. Run only with the owner's approval.
begin;
alter table mjeku.doctors       add column if not exists modules text;
alter table mjeku.prescriptions add column if not exists number  text;
commit;
notify pgrst, 'reload schema';
